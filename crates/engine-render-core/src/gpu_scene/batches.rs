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
pub(super) struct IndexedBatches(BTreeMap<(VisEncoding, u32), DrawBatch>);
impl IndexedBatches {
    pub fn add(&mut self, m: &MeshDrawInfo, flags: u32, count: u32) -> u32 {
        if m.dag.is_some() {
            return 0;
        }
        let cast = flags & INST_FLAG_CAST_SHADOW_NEAR != 0;
        let far = flags & INST_FLAG_CAST_SHADOW_FAR != 0;
        debug_assert!(!far || cast);
        // Three policies per uploaded variant: no shadows, near, near+far.
        let group = m.mesh_idx * 3 + u32::from(cast) + u32::from(far);
        let draw = self
            .0
            .entry((VisEncoding::for_indices(m.index_count), group))
            .or_insert(DrawBatch {
                batch_idx: 0,
                base_instance: 0,
                index_buffer: m.index_buffer,
                index_type: m.index_type,
                index_count: m.index_count,
                instance_count: 0,
                cast_shadow: cast,
                far_shadow_caster: far,
            });
        draw.instance_count += count;
        group
    }
    /// Optional crossfades must fit all of their visibility slots, or none.
    pub fn fits(&self) -> bool {
        self.0.len() <= GpuSceneCache::MAX_BATCHES
            && self
                .0
                .iter()
                .try_fold(0u32, |base, ((encoding, _), draw)| {
                    encoding.end(base, draw.index_count, draw.instance_count)
                })
                .is_ok()
    }
    pub fn finish(self, batches: &mut Vec<DrawBatch>, table: &mut Vec<u32>) -> Result<()> {
        anyhow::ensure!(
            self.0.len() <= GpuSceneCache::MAX_BATCHES,
            "frame needs {} traditional batches, capacity is {}",
            self.0.len(),
            GpuSceneCache::MAX_BATCHES
        );
        batches.clear();
        table.clear();
        let mut base = 0u32;
        for ((encoding, group), mut draw) in self.0 {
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
            index_buffer: vk::Buffer::null(),
            index_type: vk::IndexType::UINT16,
            dag: None,
            bvh_depth: 0,
            revision: 1,
        };
        let narrow = mesh(24, 36);
        let wide = mesh(8, 9000 * 3);
        let mut trial = IndexedBatches::default();
        trial.add(&wide, 0, WIDE_SLOTS as u32);
        assert!(trial.fits());
        trial.add(&wide, 0, 1);
        assert!(!trial.fits());
        let mut table = Vec::new();
        let mut batches = Vec::new();
        for n in [10, 200, 1] {
            let mut frame = IndexedBatches::default();
            let a = frame.add(&narrow, 0, 10000);
            let b = frame.add(&narrow, INST_FLAG_CAST_SHADOW_NEAR, 12);
            let c = frame.add(
                &wide,
                INST_FLAG_CAST_SHADOW_NEAR | INST_FLAG_CAST_SHADOW_FAR,
                n,
            );
            assert_eq!((a, b, c), (72, 73, 26));
            assert_eq!(frame.add(&narrow, 0, 9), a);
            frame.finish(&mut batches, &mut table)?;
            assert_eq!(table[c as usize], 0);
            assert_eq!(table[a as usize], 1 | (n << 12));
            assert_eq!(table[b as usize], 2 | ((n + 10009) << 12));
            assert_eq!(batches[1].instance_count, 10009);
        }
        Ok(())
    }
}
