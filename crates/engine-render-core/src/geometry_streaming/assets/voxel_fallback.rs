//! Voxel-to-triangle BFS fallback page discovery ensuring 360-degree MegaGeometry ray tracing
//! always retains a watertight coarse triangle cut beneath every voxel cluster.

use super::ReadyStreamingPage;
use anyhow::{Context, Result};
use engine_assets::{
    CHILD_PAGE_NONE, FixupChunk, GpuGeomPageHeader, GpuMeshlet, MESHLET_FLAG_VOXEL_BRICKS,
    PagedDagMetadata, decode_streaming_page_blob,
};
use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

struct StreamPageLoader<'a> {
    meta: &'a PagedDagMetadata,
    disk_file: Option<File>,
}

impl<'a> StreamPageLoader<'a> {
    fn new(meta: &'a PagedDagMetadata) -> Result<Self> {
        let disk_file = if meta.in_memory_streaming_blobs.is_none() {
            meta.file_path
                .as_ref()
                .map(|p| {
                    File::open(p).with_context(|| {
                        format!(
                            "open .ndag archive '{}' for voxel ray fallback",
                            p.display()
                        )
                    })
                })
                .transpose()?
        } else {
            None
        };
        Ok(Self { meta, disk_file })
    }

    fn load(&mut self, page_idx: u32) -> Result<Option<(FixupChunk, Vec<u8>)>> {
        let Some(s_idx) = page_idx
            .checked_sub(self.meta.num_root_pages)
            .map(|i| i as usize)
        else {
            return Ok(None);
        };
        let Some(&st) = self.meta.page_states.get(page_idx as usize) else {
            return Ok(None);
        };
        if let Some(blobs) = self.meta.in_memory_streaming_blobs.as_ref() {
            return Ok(blobs
                .get(s_idx)
                .and_then(|raw| decode_streaming_page_blob(raw, st.fixup_size, st.page_size)));
        }
        let Some(file) = self.disk_file.as_mut() else {
            return Ok(None);
        };
        file.seek(SeekFrom::Start(st.bulk_offset))
            .with_context(|| format!("seek .ndag streaming page {page_idx}"))?;
        let mut raw = vec![0u8; st.bulk_size as usize];
        file.read_exact(&mut raw)
            .with_context(|| format!("read .ndag streaming page {page_idx}"))?;
        Ok(decode_streaming_page_blob(
            &raw,
            st.fixup_size,
            st.page_size,
        ))
    }
}

/// Discover the minimal watertight triangle cut directly beneath every voxel cluster in `meta`,
/// returning `(pinned_ray_pages, min_voxel_error, preloaded_ray_pages)`.
pub(super) fn collect_voxel_ray_fallback_pages(
    meta: &PagedDagMetadata,
    runtime_asset_id: u32,
) -> Result<(Vec<bool>, f32, Vec<ReadyStreamingPage>)> {
    let nr = meta.num_root_pages as usize;
    let ns = meta.num_streaming_pages as usize;
    let mut pinned_ray_pages = vec![false; ns];
    let mut min_voxel_error = f32::INFINITY;
    let mut visited_pages = vec![false; nr + ns];
    let mut bfs: VecDeque<Cow<'_, [u8]>> = VecDeque::new();
    for (p_idx, (_, payload)) in meta.root_pages.iter().enumerate() {
        visited_pages[p_idx] = true;
        bfs.push_back(Cow::Borrowed(payload.as_slice()));
    }
    let mut decoded_streams: BTreeMap<u32, (FixupChunk, Vec<u8>)> = BTreeMap::new();
    let mut loader = StreamPageLoader::new(meta)?;

    let hdr_sz = size_of::<GpuGeomPageHeader>();
    let m_sz = size_of::<GpuMeshlet>();
    while let Some(payload) = bfs.pop_front() {
        if payload.len() < hdr_sz {
            continue;
        }
        let hdr: GpuGeomPageHeader = bytemuck::pod_read_unaligned(&payload[..hdr_sz]);
        let m_off = hdr.meshlets_off as usize;
        let Some(m_end) = m_off.checked_add(hdr.cluster_count as usize * m_sz) else {
            continue;
        };
        if m_end > payload.len() {
            continue;
        }
        for chunk in payload[m_off..m_end].chunks_exact(m_sz) {
            let m: GpuMeshlet = bytemuck::pod_read_unaligned(chunk);
            if (m.flags & MESHLET_FLAG_VOXEL_BRICKS) == 0 {
                continue;
            }
            if m.cluster_error.is_finite() {
                min_voxel_error = min_voxel_error.min(m.cluster_error);
            }
            let child_page = m.flags >> 16;
            if child_page == CHILD_PAGE_NONE || (child_page as usize) >= nr + ns {
                continue;
            }
            let mut stack = vec![child_page];
            while let Some(req) = stack.pop() {
                if req < meta.num_root_pages || visited_pages[req as usize] {
                    continue;
                }
                visited_pages[req as usize] = true;
                let s_idx = (req - meta.num_root_pages) as usize;
                pinned_ray_pages[s_idx] = true;
                let st = meta.page_states[req as usize];
                let d_start = st.deps_start as usize;
                let d_end = d_start + st.deps_count as usize;
                if let Some(deps) = meta.page_dependencies.get(d_start..d_end) {
                    for &dep in deps {
                        if dep >= meta.num_root_pages && !visited_pages[dep as usize] {
                            stack.push(dep);
                        }
                    }
                }
                if let Some((fixup, child_payload)) = loader.load(req)? {
                    bfs.push_back(Cow::Owned(child_payload.clone()));
                    decoded_streams.insert(req, (fixup, child_payload));
                }
            }
        }
    }
    let preloaded_ray_pages = decoded_streams
        .into_iter()
        .map(|(page_idx, (fixup, payload))| ReadyStreamingPage {
            receipt: None,
            runtime_asset_id,
            resource_page_idx: page_idx,
            fixup,
            payload,
        })
        .collect();
    if !min_voxel_error.is_finite() {
        min_voxel_error = 0.0;
    }
    Ok((pinned_ray_pages, min_voxel_error, preloaded_ray_pages))
}
