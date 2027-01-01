//! Prepare GPU page images and coalesce all residency changes in a transfer batch.
//! The group table lives on the GPU. Only meshlet flags need a CPU mirror.
use super::{GEOM_ROOT_BANKS, GEOM_STREAM_BANKS};
use super::{RegisteredDagAsset, ResidentStreamingPage};
use crate::layout::{DAG_BRICK_JOINT_SHIFT, GEOM_ROOT_BANK_PAGES, GEOM_STREAM_BANK_PAGES};
use anyhow::{Context, Result};
use engine_assets::{
    FIXUP_FLAG_INSTALLED, FixupChunk, GpuGeomPageHeader, GpuMeshlet, GpuPagedClusterGroup,
    GpuVoxelBrick, MESHLET_FLAG_STREAMING_LEAF, MESHLET_FLAG_VOXEL_BRICKS, PHYS_PAGE_INVALID,
    ROOT_PAGE_BYTES, STREAMING_PAGE_BYTES, pack_page_cluster,
};
use engine_rhi::{BufferHandle, StagingCopyCmd};
use engine_rhi_vulkan::StagingRingBuffer;
use std::{collections::BTreeMap, mem::offset_of};

const FLAGS: usize = offset_of!(GpuMeshlet, flags);
const RESIDENT: usize = offset_of!(GpuPagedClusterGroup, resident_page_cluster);

#[derive(Default)]
pub(super) struct PageFlags {
    offset: u32,
    words: Vec<u32>,
    // Upper bound for cs_deform_select at error zero. A positive-error
    // triangle contributes only while its finer streaming page is absent.
    pub(super) fine_skin_clusters: u32,
    leaf_only: Box<[bool]>,
}

impl PageFlags {
    /// Voxel vote weights in the archive are truncated to four influences.
    /// Culling needs the union of the joints actually used by the rasterizer.
    /// Zero denotes a heterogeneous or unrepresentable range, walked per brick.
    fn brick_joint_bits(payload: &[u8], hdr: &GpuGeomPageHeader, m: &GpuMeshlet) -> u32 {
        let stride = size_of::<GpuVoxelBrick>();
        let start = hdr.bricks_off as usize + m.vertex_offset() as usize * stride;
        let Some(bytes) = payload.get(start..start + m.vertex_count() as usize * stride) else {
            return 0;
        };
        let mut bits = 0;
        let mut side = 0.;
        for raw in bytes.chunks_exact(stride) {
            let brick = bytemuck::pod_read_unaligned::<GpuVoxelBrick>(raw);
            let joint_idx = brick.joint_idx();
            if joint_idx >= 16 - DAG_BRICK_JOINT_SHIFT
                || (bits != 0 && brick.origin_size[3] != side)
            {
                return 0;
            }
            side = brick.origin_size[3];
            bits |= 1 << (DAG_BRICK_JOINT_SHIFT + joint_idx);
        }
        bits
    }

    /// Patch the runtime copy only. Retain identical flags in the install and
    /// eviction cache so toggling the leaf bit cannot lose the brick joint mask.
    pub(super) fn prepare(payload: &mut [u8], id: u32) -> Self {
        let Some(header) = payload.get_mut(..size_of::<GpuGeomPageHeader>()) else {
            return Self::default();
        };
        let mut hdr = bytemuck::pod_read_unaligned::<GpuGeomPageHeader>(header);
        hdr.runtime_asset_id = id;
        header.copy_from_slice(bytemuck::bytes_of(&hdr));
        let start = hdr.meshlets_off as usize;
        let stride = size_of::<GpuMeshlet>();
        let count = (hdr.cluster_count as usize).min(payload.len().saturating_sub(start) / stride);
        let mut flags = Vec::with_capacity(count);
        let mut fine_skin_clusters = 0;
        let mut leaf_only = if hdr.skin_verts_off != 0 && hdr.vertices_off != 0 {
            vec![false; count].into_boxed_slice()
        } else {
            Box::default()
        };
        for c in 0..count {
            let off = start + c * stride;
            let m = bytemuck::pod_read_unaligned::<GpuMeshlet>(&payload[off..off + stride]);
            let mut word = m.flags;
            if word & MESHLET_FLAG_VOXEL_BRICKS != 0 {
                const JOINT_BITS: u32 = 0xffff & (u32::MAX << DAG_BRICK_JOINT_SHIFT);
                word = (word & !JOINT_BITS) | Self::brick_joint_bits(payload, &hdr, &m);
                let dst = off + FLAGS;
                payload[dst..dst + 4].copy_from_slice(&word.to_le_bytes());
            } else if let Some(toggle) = leaf_only.get_mut(c) {
                *toggle = m.cluster_error > 0.0;
                fine_skin_clusters +=
                    u32::from(!*toggle || word & MESHLET_FLAG_STREAMING_LEAF != 0);
            }
            flags.push(word);
        }
        Self {
            offset: hdr.meshlets_off,
            words: flags,
            fine_skin_clusters,
            leaf_only,
        }
    }

    fn set_leaf(&mut self, local: usize, leaf: bool) -> Option<(usize, u32)> {
        let word = self.words.get_mut(local)?;
        if self.leaf_only.get(local) == Some(&true)
            && (*word & MESHLET_FLAG_STREAMING_LEAF != 0) != leaf
        {
            if leaf {
                self.fine_skin_clusters += 1;
            } else {
                self.fine_skin_clusters -= 1;
            }
        }
        if leaf {
            *word |= MESHLET_FLAG_STREAMING_LEAF;
        } else {
            *word &= !MESHLET_FLAG_STREAMING_LEAF;
        }
        Some((
            self.offset as usize + local * size_of::<GpuMeshlet>() + FLAGS,
            *word,
        ))
    }
}

#[derive(Clone, Copy)]
pub(super) enum Slot {
    Root(u32),
    Stream(u32),
}

impl Slot {
    fn pack(self, local: u32) -> u32 {
        match self {
            Self::Root(i) => pack_page_cluster(true, i, local),
            Self::Stream(i) => pack_page_cluster(false, i, local),
        }
    }
}

pub(super) struct PageWrites {
    root: [BufferHandle; GEOM_ROOT_BANKS],
    streaming: [BufferHandle; GEOM_STREAM_BANKS],
    pages: BTreeMap<(BufferHandle, u64), Vec<u8>>,
    slices: BTreeMap<(BufferHandle, u64), Vec<u8>>,
    words: BTreeMap<(BufferHandle, u64), u32>,
}

impl PageWrites {
    pub(super) fn new(
        root: [BufferHandle; GEOM_ROOT_BANKS],
        streaming: [BufferHandle; GEOM_STREAM_BANKS],
    ) -> Self {
        Self {
            root,
            streaming,
            pages: BTreeMap::new(),
            slices: BTreeMap::new(),
            words: BTreeMap::new(),
        }
    }

    pub(super) fn set_stream_banks(&mut self, streaming: [BufferHandle; GEOM_STREAM_BANKS]) {
        self.streaming = streaming;
    }

    fn address(&self, slot: Slot) -> (BufferHandle, u64) {
        match slot {
            Slot::Root(i) => (
                self.root[(i / GEOM_ROOT_BANK_PAGES) as usize],
                u64::from(i % GEOM_ROOT_BANK_PAGES) * ROOT_PAGE_BYTES as u64,
            ),
            Slot::Stream(i) => (
                self.streaming[(i / GEOM_STREAM_BANK_PAGES) as usize],
                u64::from(i % GEOM_STREAM_BANK_PAGES) * STREAMING_PAGE_BYTES as u64,
            ),
        }
    }

    pub(super) fn upload(&mut self, slot: Slot, payload: Vec<u8>) {
        let base = self.address(slot);
        if let Slot::Stream(_) = slot {
            // An earlier eviction may have edited the old occupant. Only
            // examine patches inside this slot, leaving other pages alone.
            let end = (base.0, base.1 + STREAMING_PAGE_BYTES as u64);
            self.words.extract_if(base..end, |_, _| true).for_each(drop);
        }
        self.pages.insert(base, payload);
    }

    /// Stage a disjoint sub-page slice inside a fixed-offset shared 64 KiB `RootPage`.
    /// Multiple registrations within the same frame coalesce monotonic `hdr.cluster_count`
    /// updates at offset 0 so emitted `StagingCopyCmd`s remain 100% non-overlapping.
    pub(super) fn upload_slice(&mut self, slot: Slot, byte_offset: u32, bytes: Vec<u8>) {
        let (buf, page_base) = self.address(slot);
        let key = (buf, page_base + u64::from(byte_offset));
        if byte_offset == 0
            && bytes.len() == 4
            && let Some(existing) = self.slices.get_mut(&key)
            && existing.len() >= 4
        {
            existing[..4].copy_from_slice(&bytes);
            return;
        }
        self.slices.insert(key, bytes);
    }

    /// A group buffer has one kind of patch, the physical page link. Fold
    /// those writes into a new table instead of racing two transfer commands.
    pub(super) fn merge_initial_links(
        &mut self,
        buffer: BufferHandle,
        groups: &mut [GpuPagedClusterGroup],
    ) {
        let addresses = (buffer, 0)..=(buffer, u64::MAX);
        for ((_, offset), link) in self.words.extract_if(addresses, |_, _| true) {
            let stride = size_of::<GpuPagedClusterGroup>();
            debug_assert_eq!(offset as usize % stride, RESIDENT);
            groups[offset as usize / stride].resident_page_cluster = link;
        }
    }

    fn patch_flag(&mut self, slot: Slot, offset: usize, value: u32) {
        let base = self.address(slot);
        if let Some(bytes) = self.pages.get_mut(&base) {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        } else {
            self.words.insert((base.0, base.1 + offset as u64), value);
        }
    }

    /// A destination publishes the page. Eviction removes its group links
    /// and restores the streaming leaf bit on each resident parent.
    pub(super) fn update_cut(
        &mut self,
        asset: &mut RegisteredDagAsset,
        resident: &mut [Option<ResidentStreamingPage>],
        fixup: &mut FixupChunk,
        destination: Option<Slot>,
    ) {
        let installing = destination.is_some();
        for gf in &mut fixup.group_fixups {
            if (gf.flags & FIXUP_FLAG_INSTALLED != 0) == installing {
                continue;
            }
            gf.flags ^= FIXUP_FLAG_INSTALLED;
            let start = gf.first_part as usize;
            for part in fixup
                .part_fixups
                .iter()
                .skip(start)
                .take(gf.num_parts as usize)
            {
                let i = part.group_idx as usize;
                if i >= asset.group_count {
                    continue;
                }
                let link = destination.map_or(PHYS_PAGE_INVALID, |slot| {
                    slot.pack(part.first_local_cluster)
                });
                let offset = (i * size_of::<GpuPagedClusterGroup>() + RESIDENT) as u64;
                self.words.insert((asset.groups_buf.handle, offset), link);
            }
            let start = gf.first_parent as usize;
            for parent in fixup
                .parent_fixups
                .iter()
                .skip(start)
                .take(gf.num_parents as usize)
            {
                let page = parent.parent_page_idx;
                let (slot, flags) = if let Some(root) = asset.roots.get_mut(page as usize) {
                    (Slot::Root(root.slot), &mut root.flags)
                } else {
                    let Some(i) = asset.stream_slot(page) else {
                        continue;
                    };
                    let Some(p) = resident[i as usize].as_mut() else {
                        continue;
                    };
                    (Slot::Stream(i), &mut p.flags)
                };
                let before = flags.fine_skin_clusters;
                if let Some((offset, word)) =
                    flags.set_leaf(parent.parent_local_cluster as usize, !installing)
                {
                    asset.fine_skin_clusters =
                        asset.fine_skin_clusters - before + flags.fine_skin_clusters;
                    self.patch_flag(slot, offset, word);
                }
            }
        }
    }

    pub(super) fn stage(
        self,
        staging: &mut StagingRingBuffer,
        timeline: u64,
    ) -> Result<Vec<StagingCopyCmd>> {
        let mut copies =
            Vec::with_capacity(self.pages.len() + self.slices.len() + self.words.len());
        let mut copy = |(dst_buffer, dst_offset), data: &[u8]| -> Result<()> {
            let alloc = staging
                .allocate_and_write(data, 16)?
                .context("geometry upload exceeded reserved staging space")?;
            copies.push(StagingCopyCmd {
                src_buffer: alloc.buffer,
                src_offset: alloc.offset,
                dst_buffer,
                dst_offset,
                size: alloc.size,
            });
            Ok(())
        };
        for (dst, payload) in self.pages {
            copy(dst, &payload)?;
        }
        for (dst, payload) in self.slices {
            copy(dst, &payload)?;
        }
        for (dst, value) in self.words {
            copy(dst, &value.to_le_bytes())?;
        }
        if !copies.is_empty() {
            staging.mark_submitted(timeline);
        }
        Ok(copies)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_brick_mask_keeps_child_links_and_only_encodes_complete_ranges() {
        let side = 0.0625;
        let brick = |joint_idx, s| GpuVoxelBrick {
            bounds_and_meta: GpuVoxelBrick::pack_bounds_and_meta(0, joint_idx, 0),
            origin_size: [0., 0., 0., s],
            ..Default::default()
        };
        let bricks = [
            brick(0, side),
            brick(11, side),
            brick(0, side),
            brick(8, side),
            brick(12, side),
            brick(7, 2. * side),
            brick(7, side),
        ];
        let original = (0xf73a << 16) | MESHLET_FLAG_VOXEL_BRICKS | MESHLET_FLAG_STREAMING_LEAF;
        let mesh = |vertex_offset, vertex_count| GpuMeshlet {
            vertex_off_and_cnt: GpuMeshlet::pack_vertex_off_and_cnt(vertex_offset, vertex_count, 0),
            flags: original,
            ..Default::default()
        };
        let meshes = [
            mesh(2, 3),
            mesh(0, 4),
            mesh(5, 2),
            mesh(6, 2),
            GpuMeshlet {
                flags: 0xffff_0000,
                ..Default::default()
            },
        ];
        let header = GpuGeomPageHeader {
            cluster_count: meshes.len() as u32,
            meshlets_off: size_of::<GpuGeomPageHeader>() as u32,
            bricks_off: (size_of::<GpuGeomPageHeader>() + std::mem::size_of_val(&meshes)) as u32,
            ..Default::default()
        };
        let mut data = bytemuck::bytes_of(&header).to_vec();
        data.extend_from_slice(bytemuck::cast_slice(&meshes));
        data.extend_from_slice(bytemuck::cast_slice(&bricks));
        let mut flags = PageFlags::prepare(&mut data, 91);
        let expected = original | (((1 << 11) | (1 << 8) | 1) << DAG_BRICK_JOINT_SHIFT);
        assert_eq!(
            flags.words,
            [original, expected, original, original, 0xffff_0000]
        );
        let hdr: GpuGeomPageHeader = bytemuck::pod_read_unaligned(&data[..flags.offset as usize]);
        assert_eq!(hdr.runtime_asset_id, 91);
        let offset = header.meshlets_off as usize + size_of::<GpuMeshlet>() + FLAGS;
        assert_eq!(&data[offset..offset + 4], &expected.to_le_bytes());
        // Installing and evicting children must preserve the baked joint mask.
        assert_eq!(
            flags.set_leaf(1, false),
            Some((offset, expected & !MESHLET_FLAG_STREAMING_LEAF))
        );
        assert_eq!(flags.set_leaf(1, true), Some((offset, expected)));
        assert_eq!(flags.set_leaf(meshes.len(), true), None);
        assert_eq!(PageFlags::prepare(&mut data, 19).words, flags.words);
    }

    #[test]
    fn slot_reuse_cancels_only_old_writes_and_merges_current_leaf_patches() {
        let root = BufferHandle::from_raw(1);
        let stream = BufferHandle::from_raw(2);
        let second = BufferHandle::from_raw(3);
        let stream2 = BufferHandle::from_raw(4);
        let mut banks = [root; GEOM_ROOT_BANKS];
        banks[1] = second;
        let mut sbanks = [stream; GEOM_STREAM_BANKS];
        sbanks[1] = stream2;
        let mut writes = PageWrites::new(banks, sbanks);
        assert_eq!(
            writes.address(Slot::Root(GEOM_ROOT_BANK_PAGES + 2)),
            (second, 2 * ROOT_PAGE_BYTES as u64)
        );
        assert_eq!(
            writes.address(Slot::Stream(GEOM_STREAM_BANK_PAGES + 3)),
            (stream2, 3 * STREAMING_PAGE_BYTES as u64)
        );
        let slot = Slot::Stream(4);
        let offset = STREAMING_PAGE_BYTES as u64 * 4;
        writes.patch_flag(Slot::Root(4), 4, 4);
        writes.patch_flag(Slot::Stream(3), 4, 3);
        writes.patch_flag(Slot::Stream(5), 0, 5);
        writes.patch_flag(slot, 0, 123);
        writes.patch_flag(slot, 4, 456);
        writes.upload(slot, vec![0; 12]);
        writes.patch_flag(slot, 4, 1);
        writes.patch_flag(slot, 4, 2);
        assert_eq!(writes.words.len(), 3);
        assert_eq!(
            writes.words[&(stream, offset + STREAMING_PAGE_BYTES as u64)],
            5
        );
        assert_eq!(
            writes.words[&(stream, offset - STREAMING_PAGE_BYTES as u64 + 4)],
            3
        );
        assert_eq!(writes.words[&(root, ROOT_PAGE_BYTES as u64 * 4 + 4)], 4);
        assert_eq!(
            writes.pages[&(stream, offset)],
            [0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn finest_skin_bound_tracks_only_triangle_parents_that_change_cut() {
        let header = GpuGeomPageHeader {
            cluster_count: 4,
            meshlets_off: size_of::<GpuGeomPageHeader>() as u32,
            vertices_off: 320,
            skin_verts_off: 416,
            ..Default::default()
        };
        let mut payload = bytemuck::bytes_of(&header).to_vec();
        for (error, flags) in [
            (0., MESHLET_FLAG_STREAMING_LEAF),
            (0.1, MESHLET_FLAG_STREAMING_LEAF),
            (0.1, 0),
            (0., MESHLET_FLAG_VOXEL_BRICKS),
        ] {
            payload.extend_from_slice(bytemuck::bytes_of(&GpuMeshlet {
                flags,
                cluster_error: error,
                vertex_off_and_cnt: GpuMeshlet::pack_vertex_off_and_cnt(0, 3, 0),
                ..Default::default()
            }));
        }
        payload.resize(448, 0);
        let mut flags = PageFlags::prepare(&mut payload, 7);
        assert_eq!(flags.fine_skin_clusters, 2);
        for i in [0, 1, 1, 3] {
            flags.set_leaf(i, false).unwrap();
        }
        assert_eq!(flags.fine_skin_clusters, 1);
        for i in [2, 2, 1, 0, 3] {
            flags.set_leaf(i, true).unwrap();
        }
        assert_eq!(flags.fine_skin_clusters, 3);
    }
}
