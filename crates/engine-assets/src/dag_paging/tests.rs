use super::*;
use crate::crc32;
use crate::dag_bvh::{GpuMeshlet, bake_mesh_dag_bvh};
use crate::primitives;
use crate::types::{GpuSkinVertex, GpuVertex, pack_skin_vertex};
use std::fs::File;
use std::io::{Read, Seek};

#[test]
fn reject_inconsistent_ndag_counts_and_links_even_with_valid_checksums() -> anyhow::Result<()> {
    let mesh = primitives::uv_sphere(8, 6);
    let dag = bake_mesh_dag_bvh(&mesh, false).unwrap();
    let paged = pack_dag_into_pages(&mesh, &dag);
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("checked.ndag");
    let open = |p: &PagedClusterDag| -> anyhow::Result<bool> {
        // The real writer recomputes both CRCs, so only structural checks can fail.
        p.write_to_file(&path)?;
        Ok(PagedDagMetadata::load_from_file(&path).is_some())
    };
    assert!(open(&paged)?);
    let mut invalid = paged.clone();
    invalid.root_group_start = u32::MAX;
    assert!(!open(&invalid)?, "root span wraps");
    invalid = paged.clone();
    invalid.total_meshlets += 1;
    assert!(!open(&invalid)?, "cluster total disagrees with page states");
    invalid = paged.clone();
    invalid.groups[0].count_and_page = pack_group_count_and_page(1, 1);
    assert!(!open(&invalid)?, "group points outside the directory");
    invalid = paged.clone();
    invalid.bvh_nodes[0].first_child_or_group = u32::MAX;
    assert!(!open(&invalid)?, "BVH references an absent group");
    invalid = paged.clone();
    invalid.pages[0].0.part_fixups[0].first_local_cluster = 1;
    assert!(!open(&invalid)?, "fixup publishes past the page");
    invalid = paged.clone();
    invalid.pages[0]
        .0
        .parent_fixups
        .push(ParentFixup::default());
    assert!(!open(&invalid)?, "root cannot patch an earlier page");
    invalid = paged.clone();
    let page = &mut invalid.pages[0].1;
    let at = std::mem::offset_of!(GpuGeomPageHeader, resource_page_idx);
    page[at..at + 4].copy_from_slice(&1u32.to_le_bytes());
    assert!(!open(&invalid)?, "payload belongs to another page");
    let mut bytes = paged.to_bytes();
    bytes[std::mem::offset_of!(NdagHeader, header_crc32)] ^= 1;
    std::fs::write(&path, bytes)?;
    assert!(PagedDagMetadata::load_from_file(&path).is_none());
    assert!(open(&paged)?);
    Ok(())
}

#[test]
fn generated_vertices_keep_their_skin_and_attributes_in_every_page() {
    let mut mesh = primitives::uv_sphere(40, 32);
    let n = mesh.positions.len();
    mesh.joints = vec![[5, 2, 7, 0]; n];
    mesh.weights = vec![[0.5, 0.3, 0.2, 0.]; n];
    let dag = bake_mesh_dag_bvh(&mesh, false).unwrap();
    assert!(!dag.generated_vertices.is_empty());
    assert_eq!(dag.generated_vertices.len(), dag.generated_skins.len());
    assert_eq!(mesh.positions.len(), n);

    fn item<T: Pod>(bytes: &[u8], offset: u32, index: usize) -> &T {
        let stride = std::mem::size_of::<T>();
        let start = offset as usize + stride * index;
        bytemuck::from_bytes(&bytes[start..start + stride])
    }

    let paged = pack_dag_into_pages(&mesh, &dag);
    assert!(paged.has_skin_stream);
    let mut generated = 0;
    let mut raw_vert_sum = 0usize;
    let mut dedup_vert_sum = 0usize;
    for (fixup, bytes) in &paged.pages {
        let h = item::<GpuGeomPageHeader>(bytes, 0, 0);
        let mut max_vert_end = 0usize;
        for part in &fixup.part_fixups {
            let group = dag.groups[part.group_idx as usize];
            for i in 0..part.cluster_count {
                let source = dag.meshlets[(group.first_cluster + i) as usize];
                let local = item::<GpuMeshlet>(
                    bytes,
                    h.meshlets_off,
                    (part.first_local_cluster + i) as usize,
                );
                assert_eq!(source.vertex_count, local.vertex_count());
                assert_eq!(source.triangle_count, local.triangle_count());
                raw_vert_sum += local.vertex_count() as usize;
                max_vert_end =
                    max_vert_end.max((local.vertex_offset() + local.vertex_count()) as usize);
                // Verify every triangle's 3 remapped corners match the source meshlet bit-for-bit!
                for t in 0..source.triangle_count {
                    let src_tri = dag.meshlet_triangles[(source.triangle_offset + t) as usize];
                    let dst_tri = *item::<u32>(
                        bytes,
                        h.triangles_off,
                        (local.triangle_offset() + t) as usize,
                    );
                    for shift in [0u32, 8, 16] {
                        let s_local = (src_tri >> shift) & 0xFF;
                        let d_local = (dst_tri >> shift) & 0xFF;
                        let gi = dag.meshlet_vertices[(source.vertex_offset + s_local) as usize]
                            as usize;
                        let dst = (local.vertex_offset() + d_local) as usize;
                        let vertex = item::<GpuVertex>(bytes, h.vertices_off, dst);
                        let skin = item::<GpuSkinVertex>(bytes, h.skin_verts_off, dst);
                        let expected = if gi < n {
                            mesh.packed_vertex(gi)
                        } else {
                            generated += 1;
                            dag.generated_vertices[gi - n]
                        };
                        assert_eq!(bytemuck::bytes_of(vertex), bytemuck::bytes_of(&expected));
                        let expected_skin = pack_skin_vertex(mesh.joints[0], mesh.weights[0]);
                        assert_eq!(bytemuck::bytes_of(skin), bytemuck::bytes_of(&expected_skin));
                    }
                }
            }
        }
        dedup_vert_sum += max_vert_end;
    }
    assert!(generated > 0);
    assert!(
        dedup_vert_sum < raw_vert_sum,
        "expected cross-meshlet boundary vertex dedup to shrink page vertices ({dedup_vert_sum} < {raw_vert_sum})"
    );
}

/// Helper: simulate CPU `FFixupChunk` install/uninstall and formally verify that EVERY single
/// DAG path from root cut -> LOD 0 leaves hits EXACTLY ONE active leaf cluster (100% watertight!).
#[test]
fn paged_ndag_v13_fixup_chunk_and_watertight_residency_invariants() {
    // High-density skinned voxel-fallback sphere guaranteed to span multiple 128 KiB streaming pages
    let mut sphere = primitives::uv_sphere(64, 48);
    sphere.flags |=
        crate::types::MeshFlags::DAG_ELIGIBLE | crate::types::MeshFlags::ALLOW_VOXEL_FALLBACK;
    crate::foliage::skin_foliage_mesh(&mut sphere);

    let dag = bake_mesh_dag_bvh(&sphere, true).expect("bake DAG");
    let paged = pack_dag_into_pages(&sphere, &dag);

    assert!(paged.num_root_pages >= 1);
    assert!(
        paged.num_streaming_pages >= 2,
        "expected multi-page streaming DAG, got {} root + {} streaming",
        paged.num_root_pages,
        paged.num_streaming_pages
    );

    let total_pages = (paged.num_root_pages + paged.num_streaming_pages) as usize;
    assert_eq!(paged.pages.len(), total_pages);
    assert_eq!(paged.page_states.len(), total_pages);

    // 1. Verify strict size bounds & acyclic topological page dependencies (`dep < p`)
    for (p_idx, (st, (_, payload))) in paged.page_states.iter().zip(paged.pages.iter()).enumerate()
    {
        let limit = if st.is_root() {
            ROOT_PAGE_BYTES
        } else {
            STREAMING_PAGE_BYTES
        };
        assert!(
            payload.len() <= limit,
            "page {p_idx} exceeded limit {} > {limit}",
            payload.len()
        );
        assert!(st.cluster_count <= MAX_CLUSTERS_PER_PAGE);
        let deps = &paged.page_dependencies
            [st.deps_start as usize..(st.deps_start as usize + st.deps_count as usize)];
        for &dep in deps {
            assert!(
                (dep as usize) < p_idx,
                "cyclic or non-topological page dependency: page {p_idx} depends on {dep}"
            );
        }
    }

    // 2. Write `.ndag` v13 to disk and verify metadata-only open + targeted seek read.
    let dir = tempfile::tempdir().unwrap();
    let tmp_path = dir.path().join("streaming.ndag");
    // Group dependencies precede a page's sorted, unique list. A group
    // cannot name the page itself even when the page-level list is valid.
    let mut invalid = paged.clone();
    let first = paged.num_root_pages as usize;
    let state = invalid.page_states[first];
    assert!(state.deps_count > 0 && state.deps_start > 0);
    invalid.page_dependencies[state.deps_start as usize - 1] = first as u32;
    invalid.write_to_file(&tmp_path).unwrap();
    assert!(PagedDagMetadata::load_from_file(&tmp_path).is_none());
    drop(invalid);
    let file_bytes = paged.write_to_file(&tmp_path).expect("write NDAG v13");
    assert!(file_bytes > ROOT_PAGE_BYTES);

    let meta = PagedDagMetadata::load_from_file(&tmp_path).expect("load metadata+roots");
    assert!(meta.file_path.is_some());
    assert!(meta.in_memory_streaming_blobs.is_none());
    assert_eq!(meta.num_root_pages, paged.num_root_pages);
    assert_eq!(meta.num_streaming_pages, paged.num_streaming_pages);
    assert_eq!(meta.root_pages.len(), paged.num_root_pages as usize);

    // Read every streaming page independently via byte-range seek
    let mut f = File::open(&tmp_path).unwrap();
    let mut all_pages: Vec<(FixupChunk, Vec<u8>)> = meta.root_pages.clone();
    assert_eq!(meta.page_states.len(), total_pages);
    for (p_idx, st) in meta
        .page_states
        .iter()
        .enumerate()
        .skip(meta.num_root_pages as usize)
    {
        f.seek(std::io::SeekFrom::Start(st.bulk_offset)).unwrap();
        let mut raw = vec![0u8; st.bulk_size as usize];
        f.read_exact(&mut raw).unwrap();
        assert_eq!(crc32(&raw), st.page_crc32);
        let dec = decode_streaming_page_blob(&raw, st.fixup_size, st.page_size)
            .expect("decode streaming page");
        let hdr: GpuGeomPageHeader =
            *bytemuck::from_bytes(&dec.1[..std::mem::size_of::<GpuGeomPageHeader>()]);
        assert_eq!(hdr.cluster_count, st.cluster_count);
        assert_eq!(hdr.resource_page_idx, p_idx as u32);
        all_pages.push(dec);
    }
    assert!(
        meta.page_states
            .iter()
            .any(|s| s.bulk_size < s.fixup_size + s.page_size)
    );
    for ((a, b), (c, d)) in all_pages.iter().zip(&paged.pages) {
        assert_eq!(a.to_bytes(), c.to_bytes());
        assert_eq!(b, d, "disk codec changed resident geometry");
    }
    // 3. Formally simulate FFixupChunk Install (coarse->fine) AND Uninstall (fine->coarse)!
    // At EVERY step, check that the active cut at `cut_thresh = 0.0` (demanding max detail)
    // selects a 100% consistent set of clusters:
    // - Every resident non-streaming-leaf parent has its exact child group RESIDENT!
    // - Every resident streaming-leaf parent has its exact child group UNINSTALLED!
    let mut group_resident = vec![false; meta.groups.len()];
    let mut page_resident = vec![false; total_pages];
    let mut page_cluster_flags: Vec<Vec<u32>> = all_pages
        .iter()
        .map(|(_, payload)| {
            let hdr: GpuGeomPageHeader =
                *bytemuck::from_bytes(&payload[..std::mem::size_of::<GpuGeomPageHeader>()]);
            let m_off = hdr.meshlets_off as usize;
            let m_sz = std::mem::size_of::<GpuMeshlet>();
            (0..hdr.cluster_count as usize)
                .map(|c| {
                    let m: GpuMeshlet =
                        *bytemuck::from_bytes(&payload[m_off + c * m_sz..m_off + (c + 1) * m_sz]);
                    m.flags
                })
                .collect()
        })
        .collect();

    let assert_watertight_state = |page_res: &[bool], grp_res: &[bool], p_flags: &[Vec<u32>]| {
        // Root groups must ALWAYS be resident
        for (g, &resident) in grp_res
            .iter()
            .enumerate()
            .skip(meta.root_group_start as usize)
        {
            assert!(resident, "root group {g} must always be resident");
        }
        // For every installed page `p` and every cluster `c` on `p`,
        // if it has a child page `cp > p`, `STREAMING_LEAF` MUST equal `!page_res[cp]`!
        for p in 0..total_pages {
            if !page_res[p] {
                continue;
            }
            for (c, &fl) in p_flags[p].iter().enumerate() {
                let cp = fl >> 16;
                let is_leaf = (fl & MESHLET_FLAG_STREAMING_LEAF) != 0;
                if cp != CHILD_PAGE_NONE {
                    assert_eq!(
                        is_leaf, !page_res[cp as usize],
                        "watertightness violated on page {p} cluster {c}: child page {cp} resident={} but STREAMING_LEAF={is_leaf}",
                        page_res[cp as usize]
                    );
                } else {
                    assert!(
                        !is_leaf,
                        "non-streaming cluster on page {p} cluster {c} unexpectedly marked STREAMING_LEAF"
                    );
                }
            }
        }
    };

    let apply_page = |p: usize,
                      install: bool,
                      page_res: &mut [bool],
                      grp_res: &mut [bool],
                      p_flags: &mut [Vec<u32>]| {
        page_res[p] = install;
        let fx = &all_pages[p].0;
        for gf in &fx.group_fixups {
            grp_res[gf.group_idx as usize] = install;
            for pf in &fx.parent_fixups
                [gf.first_parent as usize..(gf.first_parent + gf.num_parents) as usize]
            {
                assert!(
                    page_res[pf.parent_page_idx as usize],
                    "parent page {} must be resident during fixup of page {p}",
                    pf.parent_page_idx
                );
                let f = &mut p_flags[pf.parent_page_idx as usize][pf.parent_local_cluster as usize];
                if install {
                    *f &= !MESHLET_FLAG_STREAMING_LEAF;
                } else {
                    *f |= MESHLET_FLAG_STREAMING_LEAF;
                }
            }
        }
    };

    // Install Root Pages first
    for rp in 0..(meta.num_root_pages as usize) {
        apply_page(
            rp,
            true,
            &mut page_resident,
            &mut group_resident,
            &mut page_cluster_flags,
        );
    }
    assert_watertight_state(&page_resident, &group_resident, &page_cluster_flags);

    // Incrementally install EVERY Streaming Page coarse-to-fine, asserting watertightness at EVERY step!
    for sp in (meta.num_root_pages as usize)..total_pages {
        apply_page(
            sp,
            true,
            &mut page_resident,
            &mut group_resident,
            &mut page_cluster_flags,
        );
        assert_watertight_state(&page_resident, &group_resident, &page_cluster_flags);
    }
    // When all pages are installed, ZERO clusters have STREAMING_LEAF set!
    for flags in &page_cluster_flags {
        for &fl in flags {
            assert_eq!(fl & MESHLET_FLAG_STREAMING_LEAF, 0);
        }
    }

    // Incrementally evict EVERY Streaming Page fine-to-coarse, asserting watertightness at EVERY step!
    for sp in ((meta.num_root_pages as usize)..total_pages).rev() {
        apply_page(
            sp,
            false,
            &mut page_resident,
            &mut group_resident,
            &mut page_cluster_flags,
        );
        assert_watertight_state(&page_resident, &group_resident, &page_cluster_flags);
    }
}
