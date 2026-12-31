//! Voxel-to-triangle fallback discovery for a watertight MegaGeometry ray cut.

use super::super::PageTarget;
use super::ReadyStreamingPage;
use anyhow::{Context, Result, ensure};
use engine_assets::{
    CHILD_PAGE_NONE, GpuGeomPageHeader, GpuMeshlet, MESHLET_FLAG_VOXEL_BRICKS, PagedDagMetadata,
};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

enum StreamPageLoader<'a> {
    Memory(&'a [Vec<u8>]),
    File {
        path: &'a Path,
        file: File,
        scratch: Vec<u8>,
    },
}

impl<'a> StreamPageLoader<'a> {
    fn new(meta: &'a PagedDagMetadata) -> Result<Self> {
        if let Some(blobs) = &meta.in_memory_streaming_blobs {
            return Ok(Self::Memory(blobs));
        }
        let path = meta.file_path.as_deref().context("missing .ndag source")?;
        let file = File::open(path).with_context(|| format!("open .ndag {}", path.display()))?;
        Ok(Self::File {
            path,
            file,
            scratch: Vec::new(),
        })
    }

    fn load(&mut self, meta: &PagedDagMetadata, target: PageTarget) -> Result<ReadyStreamingPage> {
        let page = target.page_in_unit;
        let state = meta.page_states[page as usize];
        match self {
            Self::Memory(blobs) => {
                let index = (page - meta.num_root_pages) as usize;
                let raw = blobs
                    .get(index)
                    .with_context(|| format!("missing page {target:?}"))?;
                ReadyStreamingPage::decode(target.unit_id, page, state, raw)
                    .with_context(|| format!("invalid in-memory page {target:?}"))
            }
            Self::File {
                path,
                file,
                scratch,
            } => {
                // The archive directory has bounded the stored range and decoded size.
                scratch.resize(state.bulk_size as usize, 0);
                file.seek(SeekFrom::Start(state.bulk_offset))
                    .and_then(|_| file.read_exact(scratch))
                    .with_context(|| {
                        format!(
                            "read {} at {} for {target:?}",
                            path.display(),
                            state.bulk_offset
                        )
                    })?;
                target.decode_file_page(path, state, scratch)
            }
        }
    }
}

/// Discover the minimal watertight triangle cut directly beneath every voxel cluster in `meta`,
/// returning `(pinned_ray_pages, min_voxel_error, preloaded_ray_pages)`.
pub(super) fn collect_voxel_ray_fallback_pages(
    meta: &PagedDagMetadata,
    runtime_asset_id: u32,
    generation: u64,
) -> Result<(Vec<bool>, f32, Vec<ReadyStreamingPage>)> {
    let nr = meta.num_root_pages as usize;
    let ns = meta.num_streaming_pages as usize;
    let mut pinned_ray_pages = vec![false; ns];
    let mut min_voxel_error = f32::INFINITY;
    let mut loader = StreamPageLoader::new(meta)?;
    let mut stack = Vec::new();
    let mut preloaded: Vec<ReadyStreamingPage> = Vec::new();
    // The result vector doubles as the BFS queue. Each decoded page has only
    // one owner as it moves from discovery to the render-thread upload batch.
    let mut cursor = 0;
    while cursor < nr + preloaded.len() {
        let payload = if cursor < nr {
            &meta.root_pages[cursor].1
        } else {
            &preloaded[cursor - nr].payload
        };
        cursor += 1;
        let header = payload
            .get(..size_of::<GpuGeomPageHeader>())
            .context("missing page header")?;
        let hdr = bytemuck::pod_read_unaligned::<GpuGeomPageHeader>(header);
        let meshlets = payload
            .get(hdr.meshlets_off as usize..)
            .and_then(|tail| {
                tail.get(..(hdr.cluster_count as usize).checked_mul(size_of::<GpuMeshlet>())?)
            })
            .context("invalid voxel meshlet range")?;
        for chunk in meshlets.as_chunks::<{ size_of::<GpuMeshlet>() }>().0 {
            let m: GpuMeshlet = bytemuck::pod_read_unaligned(chunk);
            if (m.flags & MESHLET_FLAG_VOXEL_BRICKS) == 0 {
                continue;
            }
            if m.cluster_error.is_finite() {
                min_voxel_error = min_voxel_error.min(m.cluster_error);
            }
            let child_page = m.flags >> 16;
            if child_page != CHILD_PAGE_NONE {
                stack.push(child_page);
            }
        }
        while let Some(page) = stack.pop() {
            if page < meta.num_root_pages {
                continue;
            }
            let index = (page - meta.num_root_pages) as usize;
            ensure!(
                index < ns,
                "voxel fallback page {page} outside .ndag directory"
            );
            if std::mem::replace(&mut pinned_ray_pages[index], true) {
                continue;
            }
            let target = PageTarget {
                unit_id: runtime_asset_id,
                generation,
                page_in_unit: page,
            };
            preloaded.push(loader.load(meta, target)?);
            // ViewHints::propagate checked dependency spans and parent order before registration.
            let state = meta.page_states[page as usize];
            let start = state.deps_start as usize;
            stack.extend_from_slice(
                &meta.page_dependencies[start..start + state.deps_count as usize],
            );
        }
    }
    preloaded.sort_unstable_by_key(|page| page.resource_page_idx);
    if !min_voxel_error.is_finite() {
        min_voxel_error = 0.0;
    }
    Ok((pinned_ray_pages, min_voxel_error, preloaded))
}
