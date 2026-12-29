//! Fixed-Offset Append-Only Shared 64 KiB `RootPage` Sub-Allocator (`shared_root.rs`).
//!
//! Small single-root, zero-streaming, non-voxel `.ndag` meshes (e.g. `< 16–24 KiB` props,
//! neon signs, lights, small HLOD merged tiles) share a single 64 KiB physical `RootPage`
//! instead of wasting a full 64 KiB slot per asset.
//!
//! ## Zero-Race Concurrent Frame Safety
//! Because `meshlets_off`, `vertices_off`, `skin_verts_off`, `triangles_off`, and `bone_inf_off`
//! are fixed at creation time for each shared page, appending a new asset writes strictly
//! disjoint tail byte slices (`[c_base..c_end)`, `[v_base..v_end)`, `[t_base..t_end)`).
//! Already-resident sibling assets on in-flight Frame `N-1` are never moved or overwritten,
//! and shaders (`fetchPagedCluster`) require zero layout changes.

use engine_assets::{
    FixupChunk, GpuGeomPageHeader, GpuMeshlet, GpuSkinVertex, GpuVertex, PAGE_FLAG_HAS_SKIN,
    PAGE_FLAG_IS_ROOT, ROOT_PAGE_BYTES,
};

#[derive(Clone, Copy, Debug)]
struct FixedLayout {
    max_clusters: usize,
    max_verts: usize,
    max_tris: usize,
    max_bone_infs: usize,
    meshlets_off: u32,
    vertices_off: u32,
    skin_verts_off: u32,
    triangles_off: u32,
    bone_inf_off: u32,
    has_skin: bool,
}

const UNSKINNED_LAYOUT: FixedLayout = FixedLayout {
    max_clusters: 128,
    max_verts: 1_664,
    max_tris: 4_336,
    max_bone_infs: 0,
    meshlets_off: 64,
    vertices_off: 8_256,
    skin_verts_off: 0,
    triangles_off: 48_192,
    bone_inf_off: 0,
    has_skin: false,
};

const SKINNED_LAYOUT: FixedLayout = FixedLayout {
    max_clusters: 96,
    max_verts: 1_200,
    max_tris: 4_400,
    max_bone_infs: 832,
    meshlets_off: 64,
    vertices_off: 6_208,
    skin_verts_off: 35_008,
    triangles_off: 44_608,
    bone_inf_off: 62_208,
    has_skin: true,
};

const _: () = {
    assert!(size_of::<GpuGeomPageHeader>() == 64);
    assert!(size_of::<GpuMeshlet>() == 64);
    assert!(size_of::<GpuVertex>() == 24);
    assert!(size_of::<GpuSkinVertex>() == 8);
    // Unskinned exact 65,536 B layout (all 16-byte aligned)
    assert!(UNSKINNED_LAYOUT.meshlets_off == 64);
    assert!(
        UNSKINNED_LAYOUT.vertices_off as usize
            == UNSKINNED_LAYOUT.meshlets_off as usize + UNSKINNED_LAYOUT.max_clusters * 64
    );
    assert!(
        UNSKINNED_LAYOUT.triangles_off as usize
            == UNSKINNED_LAYOUT.vertices_off as usize + UNSKINNED_LAYOUT.max_verts * 24
    );
    assert!(
        UNSKINNED_LAYOUT.triangles_off as usize + UNSKINNED_LAYOUT.max_tris * 4 == ROOT_PAGE_BYTES
    );
    assert!(UNSKINNED_LAYOUT.vertices_off.is_multiple_of(16));
    assert!(UNSKINNED_LAYOUT.triangles_off.is_multiple_of(16));

    // Skinned exact 65,536 B layout (all 16-byte aligned)
    assert!(SKINNED_LAYOUT.meshlets_off == 64);
    assert!(
        SKINNED_LAYOUT.vertices_off as usize
            == SKINNED_LAYOUT.meshlets_off as usize + SKINNED_LAYOUT.max_clusters * 64
    );
    assert!(
        SKINNED_LAYOUT.skin_verts_off as usize
            == SKINNED_LAYOUT.vertices_off as usize + SKINNED_LAYOUT.max_verts * 24
    );
    assert!(
        SKINNED_LAYOUT.triangles_off as usize
            == SKINNED_LAYOUT.skin_verts_off as usize + SKINNED_LAYOUT.max_verts * 8
    );
    assert!(
        SKINNED_LAYOUT.bone_inf_off as usize
            == SKINNED_LAYOUT.triangles_off as usize + SKINNED_LAYOUT.max_tris * 4
    );
    assert!(
        SKINNED_LAYOUT.bone_inf_off as usize + SKINNED_LAYOUT.max_bone_infs * 4 == ROOT_PAGE_BYTES
    );
    assert!(SKINNED_LAYOUT.vertices_off.is_multiple_of(16));
    assert!(SKINNED_LAYOUT.skin_verts_off.is_multiple_of(16));
    assert!(SKINNED_LAYOUT.triangles_off.is_multiple_of(16));
    assert!(SKINNED_LAYOUT.bone_inf_off.is_multiple_of(16));
};

/// Maximum single-asset share eligible for packing into a shared 64 KiB `RootPage`
/// (ensures at least 2–64 small assets pack per page without fragmenting large roots).
const MAX_SHARED_CLUSTERS: usize = 32;
const MAX_SHARED_VERTS_UNSKINNED: usize = 832;
const MAX_SHARED_VERTS_SKINNED: usize = 600;
const MAX_SHARED_TRIS: usize = 2_168;
const MAX_SHARED_BONE_INFS: usize = 416;

/// Parsed raw triangle-only single-root page ready for relocation into a shared bin.
pub(super) struct ParsedSmallRoot {
    has_skin: bool,
    meshlets: Vec<GpuMeshlet>,
    verts: Vec<GpuVertex>,
    skin_verts: Vec<GpuSkinVertex>,
    tris: Vec<u32>,
    bone_infs: Vec<u32>,
}

impl ParsedSmallRoot {
    /// Inspect a single-root, zero-streaming, non-voxel page payload and extract its arrays
    /// if it qualifies for shared 64 KiB `RootPage` packing.
    pub(super) fn try_parse(payload: &[u8]) -> Option<Self> {
        if payload.len() < size_of::<GpuGeomPageHeader>() {
            return None;
        }
        let hdr = bytemuck::pod_read_unaligned::<GpuGeomPageHeader>(
            &payload[..size_of::<GpuGeomPageHeader>()],
        );
        if hdr.bricks_off != 0
            || hdr.cells_off != 0
            || (hdr.page_flags & engine_assets::PAGE_FLAG_HAS_VOXELS) != 0
        {
            return None;
        }
        let has_skin = (hdr.page_flags & PAGE_FLAG_HAS_SKIN) != 0 || hdr.skin_verts_off != 0;
        let clusters = hdr.cluster_count as usize;
        if clusters == 0 || clusters > MAX_SHARED_CLUSTERS {
            return None;
        }

        let m_start = hdr.meshlets_off as usize;
        let m_end = m_start.checked_add(clusters * size_of::<GpuMeshlet>())?;
        if m_end > payload.len() {
            return None;
        }
        let mut meshlets = Vec::with_capacity(clusters);
        let mut max_vert_end = 0usize;
        let mut max_tri_end = 0usize;
        let mut max_bone_end = 0usize;
        for chunk in payload[m_start..m_end]
            .as_chunks::<{ size_of::<GpuMeshlet>() }>()
            .0
        {
            let m = bytemuck::pod_read_unaligned::<GpuMeshlet>(chunk);
            if (m.flags & engine_assets::MESHLET_FLAG_VOXEL_BRICKS) != 0 {
                return None;
            }
            max_vert_end = max_vert_end.max(m.vertex_offset() as usize + m.vertex_count() as usize);
            max_tri_end =
                max_tri_end.max(m.triangle_offset() as usize + m.triangle_count() as usize);
            if m.bone_influence_count() > 0 {
                max_bone_end = max_bone_end
                    .max(m.bone_influence_offset() as usize + m.bone_influence_count() as usize);
            }
            meshlets.push(m);
        }

        let max_v_cap = if has_skin {
            MAX_SHARED_VERTS_SKINNED
        } else {
            MAX_SHARED_VERTS_UNSKINNED
        };
        if max_vert_end == 0
            || max_tri_end == 0
            || max_vert_end > max_v_cap
            || max_tri_end > MAX_SHARED_TRIS
            || max_bone_end > MAX_SHARED_BONE_INFS
            || (!has_skin && max_bone_end > 0)
        {
            return None;
        }

        let v_start = hdr.vertices_off as usize;
        let v_end = v_start.checked_add(max_vert_end * size_of::<GpuVertex>())?;
        if v_start == 0 || v_end > payload.len() {
            return None;
        }
        let verts: Vec<GpuVertex> = payload[v_start..v_end]
            .as_chunks::<{ size_of::<GpuVertex>() }>()
            .0
            .iter()
            .map(|bytes| bytemuck::pod_read_unaligned(bytes))
            .collect();

        let skin_verts = if has_skin {
            let s_start = hdr.skin_verts_off as usize;
            let s_end = s_start.checked_add(max_vert_end * size_of::<GpuSkinVertex>())?;
            if s_start == 0 || s_end > payload.len() {
                return None;
            }
            payload[s_start..s_end]
                .as_chunks::<{ size_of::<GpuSkinVertex>() }>()
                .0
                .iter()
                .map(|bytes| bytemuck::pod_read_unaligned(bytes))
                .collect()
        } else {
            Vec::new()
        };

        let t_start = hdr.triangles_off as usize;
        let t_end = t_start.checked_add(max_tri_end * size_of::<u32>())?;
        if t_start == 0 || t_end > payload.len() {
            return None;
        }
        let tris: Vec<u32> = payload[t_start..t_end]
            .as_chunks::<{ size_of::<u32>() }>()
            .0
            .iter()
            .map(|bytes| bytemuck::pod_read_unaligned(bytes))
            .collect();

        let bone_infs = if max_bone_end > 0 {
            let b_start = hdr.bone_inf_off as usize;
            let b_end = b_start.checked_add(max_bone_end * size_of::<u32>())?;
            if b_start == 0 || b_end > payload.len() {
                return None;
            }
            payload[b_start..b_end]
                .as_chunks::<{ size_of::<u32>() }>()
                .0
                .iter()
                .map(|bytes| bytemuck::pod_read_unaligned(bytes))
                .collect()
        } else {
            Vec::new()
        };

        Some(Self {
            has_skin,
            meshlets,
            verts,
            skin_verts,
            tris,
            bone_infs,
        })
    }
}

/// Disjoint byte-range upload slice inside a shared 64 KiB physical `RootPage`.
pub(super) struct SharedSliceUpload {
    pub(super) byte_offset: u32,
    pub(super) bytes: Vec<u8>,
}

/// Allocation result when placing a small asset into a shared 64 KiB `RootPage`.
pub(super) struct SharedRootPlacement {
    pub(super) bin_id: u32,
    pub(super) phys_slot: u32,
    pub(super) cluster_base: u32,
    pub(super) cluster_count: u32,
    pub(super) slices: Vec<SharedSliceUpload>,
}

struct SharedRootBin {
    phys_slot: u32,
    layout: FixedLayout,
    used_clusters: usize,
    used_verts: usize,
    used_tris: usize,
    used_bone_infs: usize,
    live_assets: u32,
    initialized: bool,
}

impl SharedRootBin {
    fn new(phys_slot: u32, has_skin: bool) -> Self {
        Self {
            phys_slot,
            layout: if has_skin {
                SKINNED_LAYOUT
            } else {
                UNSKINNED_LAYOUT
            },
            used_clusters: 0,
            used_verts: 0,
            used_tris: 0,
            used_bone_infs: 0,
            live_assets: 0,
            initialized: false,
        }
    }

    fn fits(&self, parsed: &ParsedSmallRoot) -> bool {
        self.layout.has_skin == parsed.has_skin
            && self.used_clusters + parsed.meshlets.len() <= self.layout.max_clusters
            && self.used_verts + parsed.verts.len() <= self.layout.max_verts
            && self.used_tris + parsed.tris.len() <= self.layout.max_tris
            && self.used_bone_infs + parsed.bone_infs.len() <= self.layout.max_bone_infs
    }

    fn append(&mut self, parsed: ParsedSmallRoot, fixup: &mut FixupChunk) -> SharedRootPlacement {
        let c_base = self.used_clusters as u32;
        let v_base = self.used_verts as u32;
        let t_base = self.used_tris as u32;
        let b_base = self.used_bone_infs as u32;
        let c_cnt = parsed.meshlets.len() as u32;

        // Relocate page-local vertex/triangle/bone offsets in every appended meshlet.
        let mut relocated = parsed.meshlets;
        for m in &mut relocated {
            let v_off = m.vertex_offset() + v_base;
            let t_off = m.triangle_offset() + t_base;
            let b_off = if m.bone_influence_count() > 0 {
                m.bone_influence_offset() + b_base
            } else {
                0
            };
            m.vertex_off_and_cnt = GpuMeshlet::pack_vertex_off_and_cnt(
                v_off,
                m.vertex_count(),
                m.bone_influence_count(),
            );
            m.tri_off_and_cnt = GpuMeshlet::pack_tri_off_and_cnt(t_off, m.triangle_count());
            m.bone_off_and_meta = GpuMeshlet::pack_bone_off_and_meta(b_off, m.is_root_cut());
        }

        // Shift `FixupChunk.part_fixups` local cluster start by `c_base` so `GpuPagedClusterGroup`
        // points straight to this asset's slice inside the shared 64 KiB page!
        for part in &mut fixup.part_fixups {
            part.first_local_cluster += c_base;
        }

        self.used_clusters += relocated.len();
        self.used_verts += parsed.verts.len();
        self.used_tris += parsed.tris.len();
        self.used_bone_infs += parsed.bone_infs.len();
        self.live_assets += 1;

        let mut slices = Vec::with_capacity(6);
        if !self.initialized {
            let hdr = GpuGeomPageHeader {
                cluster_count: self.used_clusters as u32,
                meshlets_off: self.layout.meshlets_off,
                vertices_off: self.layout.vertices_off,
                skin_verts_off: self.layout.skin_verts_off,
                triangles_off: self.layout.triangles_off,
                bricks_off: 0,
                cells_off: 0,
                bone_inf_off: self.layout.bone_inf_off,
                payload_bytes: ROOT_PAGE_BYTES as u32,
                page_flags: PAGE_FLAG_IS_ROOT
                    | if self.layout.has_skin {
                        PAGE_FLAG_HAS_SKIN
                    } else {
                        0
                    },
                runtime_asset_id: u32::MAX,
                resource_page_idx: 0,
                _pad: [0; 4],
            };
            slices.push(SharedSliceUpload {
                byte_offset: 0,
                bytes: bytemuck::bytes_of(&hdr).to_vec(),
            });
            self.initialized = true;
        } else {
            // Disjoint 4-byte monotonic update of `hdr.cluster_count` (offset 0) only!
            slices.push(SharedSliceUpload {
                byte_offset: 0,
                bytes: (self.used_clusters as u32).to_le_bytes().to_vec(),
            });
        }

        slices.push(SharedSliceUpload {
            byte_offset: self.layout.meshlets_off + c_base * size_of::<GpuMeshlet>() as u32,
            bytes: bytemuck::cast_slice(&relocated).to_vec(),
        });
        slices.push(SharedSliceUpload {
            byte_offset: self.layout.vertices_off + v_base * size_of::<GpuVertex>() as u32,
            bytes: bytemuck::cast_slice(&parsed.verts).to_vec(),
        });
        if self.layout.has_skin && !parsed.skin_verts.is_empty() {
            slices.push(SharedSliceUpload {
                byte_offset: self.layout.skin_verts_off
                    + v_base * size_of::<GpuSkinVertex>() as u32,
                bytes: bytemuck::cast_slice(&parsed.skin_verts).to_vec(),
            });
        }
        slices.push(SharedSliceUpload {
            byte_offset: self.layout.triangles_off + t_base * size_of::<u32>() as u32,
            bytes: bytemuck::cast_slice(&parsed.tris).to_vec(),
        });
        if self.layout.has_skin && !parsed.bone_infs.is_empty() {
            slices.push(SharedSliceUpload {
                byte_offset: self.layout.bone_inf_off + b_base * size_of::<u32>() as u32,
                bytes: bytemuck::cast_slice(&parsed.bone_infs).to_vec(),
            });
        }

        SharedRootPlacement {
            bin_id: 0,
            phys_slot: self.phys_slot,
            cluster_base: c_base,
            cluster_count: c_cnt,
            slices,
        }
    }
}

/// Manages all shared 64 KiB `RootPage` bins (separate open cursors for unskinned vs skinned).
#[derive(Default)]
pub(super) struct SharedRootPool {
    bins: Vec<Option<SharedRootBin>>,
    free_bins: Vec<u32>,
    active_unskinned: Option<u32>,
    active_skinned: Option<u32>,
}

impl SharedRootPool {
    /// Returns `true` if `parsed` fits in the already-open active bin (needing 0 new physical slots).
    pub(super) fn fits_open_bin(&self, parsed: &ParsedSmallRoot) -> bool {
        let active = if parsed.has_skin {
            self.active_skinned
        } else {
            self.active_unskinned
        };
        active
            .and_then(|id| self.bins.get(id as usize)?.as_ref())
            .is_some_and(|bin| bin.fits(parsed))
    }

    /// Place `parsed` into an open shared bin, allocating a fresh physical root slot via `alloc_slot`
    /// only when the current bin is absent or full.
    pub(super) fn allocate(
        &mut self,
        parsed: ParsedSmallRoot,
        fixup: &mut FixupChunk,
        alloc_slot: impl FnOnce() -> Option<u32>,
    ) -> Option<(SharedRootPlacement, bool)> {
        let active_slot = if parsed.has_skin {
            &mut self.active_skinned
        } else {
            &mut self.active_unskinned
        };
        if let Some(bin_id) = *active_slot
            && let Some(bin) = self.bins[bin_id as usize].as_mut()
            && bin.fits(&parsed)
        {
            let mut place = bin.append(parsed, fixup);
            place.bin_id = bin_id;
            return Some((place, false));
        }

        let phys_slot = alloc_slot()?;
        let bin_id = if let Some(id) = self.free_bins.pop() {
            self.bins[id as usize] = Some(SharedRootBin::new(phys_slot, parsed.has_skin));
            id
        } else {
            let id = self.bins.len() as u32;
            self.bins
                .push(Some(SharedRootBin::new(phys_slot, parsed.has_skin)));
            id
        };
        *active_slot = Some(bin_id);
        let bin = self.bins[bin_id as usize].as_mut().unwrap();
        let mut place = bin.append(parsed, fixup);
        place.bin_id = bin_id;
        Some((place, true))
    }

    /// Decrement refcount on `bin_id`. Returns `Some(phys_slot)` to return to `free_root_slots`
    /// only when the last referencing asset in that shared page unregisters.
    pub(super) fn release(&mut self, bin_id: u32) -> Option<u32> {
        let bin = self.bins.get_mut(bin_id as usize)?.as_mut()?;
        bin.live_assets = bin.live_assets.saturating_sub(1);
        if bin.live_assets > 0 {
            return None;
        }
        let phys_slot = bin.phys_slot;
        if self.active_unskinned == Some(bin_id) {
            self.active_unskinned = None;
        }
        if self.active_skinned == Some(bin_id) {
            self.active_skinned = None;
        }
        self.bins[bin_id as usize] = None;
        self.free_bins.push(bin_id);
        Some(phys_slot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_assets::{MeshFlags, bake_mesh_dag_bvh, pack_dag_into_pages, primitives};

    #[test]
    fn small_meshes_pack_densely_into_one_shared_root_page_with_disjoint_slices() {
        let mut cube = primitives::unit_cube();
        cube.flags = MeshFlags::DAG_ELIGIBLE;
        let dag = bake_mesh_dag_bvh(&cube, false).expect("12-tri cube bakes into DAG");
        let paged = pack_dag_into_pages(&cube, &dag);
        assert_eq!(paged.num_root_pages, 1);
        assert_eq!(paged.num_streaming_pages, 0);

        let mut pool = SharedRootPool::default();
        let mut next_slot = 0u32;
        let mut placements = Vec::new();
        let mut page_mem = vec![0u8; ROOT_PAGE_BYTES];

        for i in 0..50u32 {
            let (mut fixup, payload) = paged.pages[0].clone();
            let parsed = ParsedSmallRoot::try_parse(&payload).expect("small cube qualifies");
            let (place, allocated_new) = pool
                .allocate(parsed, &mut fixup, || {
                    let s = next_slot;
                    next_slot += 1;
                    Some(s)
                })
                .expect("shared placement succeeds");
            assert_eq!(
                allocated_new,
                i == 0,
                "all 50 cubes must fit in 1 root page"
            );
            assert_eq!(place.phys_slot, 0);
            assert_eq!(fixup.part_fixups[0].first_local_cluster, i);
            for s in &place.slices {
                let start = s.byte_offset as usize;
                let end = start + s.bytes.len();
                assert!(end <= ROOT_PAGE_BYTES);
                page_mem[start..end].copy_from_slice(&s.bytes);
            }
            placements.push(place);
        }

        // Verify reconstructed GPU page header & relocated 50th meshlet offsets.
        let hdr = bytemuck::pod_read_unaligned::<GpuGeomPageHeader>(&page_mem[..64]);
        assert_eq!(hdr.cluster_count, 50);
        assert_eq!(hdr.meshlets_off, UNSKINNED_LAYOUT.meshlets_off);
        let m49_off = hdr.meshlets_off as usize + 49 * size_of::<GpuMeshlet>();
        let m49 = bytemuck::pod_read_unaligned::<GpuMeshlet>(
            &page_mem[m49_off..m49_off + size_of::<GpuMeshlet>()],
        );
        assert_eq!(m49.vertex_offset(), 49 * 24);
        assert_eq!(m49.triangle_offset(), 49 * 12);

        // Release first 49 -> physical slot stays alive; release 50th -> slot reclaimed!
        for p in &placements[..49] {
            assert_eq!(pool.release(p.bin_id), None);
        }
        assert_eq!(pool.release(placements[49].bin_id), Some(0));
    }
}
