//! Fast static-block TLAS instance and binding emission (parallelized across worker threads).

use super::RayMaterial;
use super::surfaces::{self, Blas, Instances, Surface};
use anyhow::Result;
use engine_assets::MaterialKey;
use engine_core::AssetId;
use engine_rhi::GeometryInstanceFlags;
use engine_rhi_vulkan::mega::RayInstance;
use std::collections::HashMap;

/// Fast row-major 3×4 affine transform + 3×3 determinant check directly from `StaticRow::model`,
/// avoiding per-instance `Mat4` construction, 4×4 determinant, and transpose round-trips.
#[inline]
pub(super) fn static_row_transform(m: [[f32; 4]; 3], delta: glam::Vec3) -> Option<[f32; 12]> {
    let [r0, r1, r2] = m;
    let out = [
        r0[0],
        r0[1],
        r0[2],
        r0[3] + delta.x,
        r1[0],
        r1[1],
        r1[2],
        r1[3] + delta.y,
        r2[0],
        r2[1],
        r2[2],
        r2[3] + delta.z,
    ];
    if !out.iter().all(|v| v.is_finite()) {
        return None;
    }
    let det = r0[0] * (r1[1] * r2[2] - r1[2] * r2[1]) - r0[1] * (r1[0] * r2[2] - r1[2] * r2[0])
        + r0[2] * (r1[0] * r2[1] - r1[1] * r2[0]);
    (det.abs() >= 1e-12).then_some(out)
}

/// Per-frame direct-mapped L1 caches eliminating ~30k SipHash lookups/frame across
/// HLOD tree-ordered and `FastGeoStaticCluster` static pages.
#[derive(Default)]
pub(super) struct StaticEmitCache {
    blas_l1: Vec<(u64, AssetId, Option<Blas>)>,
    mat_l1: Vec<(u64, AssetId, RayMaterial)>,
}

impl StaticEmitCache {
    #[inline]
    pub(super) fn ensure_sized(&mut self) {
        if self.blas_l1.len() != 1024 {
            self.blas_l1.resize(1024, (0, AssetId::INVALID, None));
        }
        if self.mat_l1.len() != 512 {
            self.mat_l1
                .resize(512, (0, AssetId::INVALID, RayMaterial::default()));
        }
    }

    #[inline]
    pub(super) fn lookup_blas(
        &mut self,
        epoch: u64,
        id: AssetId,
        bottom: &HashMap<AssetId, Blas>,
    ) -> Option<Blas> {
        let idx = ((id.0 as usize) ^ ((id.0 >> 17) as usize)) & 1023;
        let entry = self.blas_l1[idx];
        if entry.0 == epoch && entry.1 == id {
            return entry.2;
        }
        let resolved = bottom.get(&id).copied();
        self.blas_l1[idx] = (epoch, id, resolved);
        resolved
    }

    #[inline]
    pub(super) fn lookup_material(
        &mut self,
        epoch: u64,
        id: AssetId,
        materials: &dyn Fn(MaterialKey) -> RayMaterial,
    ) -> RayMaterial {
        let idx = ((id.0 as usize) ^ ((id.0 >> 15) as usize)) & 511;
        let entry = self.mat_l1[idx];
        if entry.0 == epoch && entry.1 == id {
            return entry.2;
        }
        let resolved = materials(MaterialKey::new(id));
        self.mat_l1[idx] = (epoch, id, resolved);
        resolved
    }
}

/// Static blocks come last so they never grow the sparse motion index.
/// Pre-resolve page metadata via direct-mapped L1 caches, then assemble RayInstance + Binding
/// rows directly into pre-reserved high-water output slices in parallel (zero worker allocs,
/// zero memcpy, zero single-threaded id_and_mask fixup on normal frames).
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_static_pages(
    blocks: &crate::static_scene::StaticFrame,
    bottom: &HashMap<AssetId, Blas>,
    wind_map: &HashMap<(AssetId, u32), Blas>,
    wind_base: Option<u32>,
    camera_world_pos: glam::DVec3,
    materials: &dyn Fn(MaterialKey) -> RayMaterial,
    workers: &engine_jobs::WorkerPool,
    epoch: u64,
    cache: &mut StaticEmitCache,
    instances: &mut Instances,
    wind_hits_out: &mut u32,
) -> Result<()> {
    struct StaticPageJob<'a> {
        page: &'a crate::static_scene::StaticPage,
        blas: Blas,
        delta: glam::Vec3,
        surface: Surface,
        has_active_wind: bool,
    }
    cache.ensure_sized();
    // At most 16 wind poses are active per frame; pre-collect their distinct mesh IDs so
    // non-deformed foliage pages skip all per-row `wind_map` HashMap probes!
    let mut active_wind_meshes: [AssetId; 16] = [AssetId::INVALID; 16];
    let mut active_wind_mesh_len = 0usize;
    if wind_base.is_some() && !wind_map.is_empty() {
        for &(mesh_id, _) in wind_map.keys() {
            if !active_wind_meshes[..active_wind_mesh_len].contains(&mesh_id)
                && active_wind_mesh_len < active_wind_meshes.len()
            {
                active_wind_meshes[active_wind_mesh_len] = mesh_id;
                active_wind_mesh_len += 1;
            }
        }
    }
    let wind_meshes = &active_wind_meshes[..active_wind_mesh_len];

    let mut page_jobs = Vec::with_capacity(blocks.pages.len() + blocks.fast_geo_pages.len());
    let mut static_row_total = 0usize;
    for page in blocks.all_ray_sources() {
        if page.rows.is_empty() {
            continue;
        }
        if let Some(blas) = cache.lookup_blas(epoch, page.mesh, bottom) {
            let material = cache.lookup_material(epoch, page.material, materials);
            let has_active_wind =
                page.wind && !wind_meshes.is_empty() && wind_meshes.contains(&page.mesh);
            static_row_total += page.rows.len();
            page_jobs.push(StaticPageJob {
                page,
                blas,
                delta: (page.origin - camera_world_pos).as_vec3(),
                surface: Surface {
                    material,
                    tint: page.tint,
                    casts: page.cast_shadow,
                },
                has_active_wind,
            });
        }
    }
    if static_row_total == 0 {
        return Ok(());
    }
    if static_row_total >= 512 && page_jobs.len() > 1 && workers.total_slots() > 1 {
        let num_workers = workers.total_slots().min(page_jobs.len());
        let target_rows = static_row_total.div_ceil(num_workers).max(1);
        let (base, mut tlas_rem, mut rows_rem) = instances.reserve_static_tail(static_row_total);

        struct WorkSlice<'a> {
            jobs: &'a [StaticPageJob<'a>],
            tlas: &'a mut [RayInstance],
            rows: &'a mut [surfaces::Binding],
            start_rel: usize,
            base_index: u32,
        }
        let mut work = Vec::with_capacity(num_workers + 1);
        let mut job_start = 0usize;
        let mut rel_offset = 0usize;
        while job_start < page_jobs.len() {
            let mut job_end = job_start;
            let mut chunk_rows = 0usize;
            while job_end < page_jobs.len() && (chunk_rows == 0 || chunk_rows < target_rows) {
                chunk_rows += page_jobs[job_end].page.rows.len();
                job_end += 1;
            }
            let (tlas_part, tlas_rest) = tlas_rem.split_at_mut(chunk_rows);
            let (rows_part, rows_rest) = rows_rem.split_at_mut(chunk_rows);
            tlas_rem = tlas_rest;
            rows_rem = rows_rest;
            work.push(WorkSlice {
                jobs: &page_jobs[job_start..job_end],
                tlas: tlas_part,
                rows: rows_part,
                start_rel: rel_offset,
                base_index: (base + rel_offset) as u32,
            });
            rel_offset += chunk_rows;
            job_start = job_end;
        }
        debug_assert_eq!(rel_offset, static_row_total);

        let stats = workers.try_map_mut_with_priority(
            engine_jobs::JobPriority::High,
            &mut work,
            |slice, _| -> Result<_> {
                let mut written = 0usize;
                let mut needs_coverage = false;
                let mut fixed_opaque = true;
                let mut wind_hits = 0u32;
                let base_index = slice.base_index;
                for job in slice.jobs {
                    let mask_hi = (2u32 | u32::from(job.surface.casts)) << 24;
                    let flags = if job.surface.material.cutout {
                        GeometryInstanceFlags::FORCE_NO_OPAQUE.as_raw() << 24
                    } else {
                        0
                    };
                    let page_coverage = job.surface.material.cutout && job.surface.casts;
                    let page_fixed_opaque =
                        !job.surface.material.cutout && !job.surface.material.interpreted;
                    let use_page_wind = wind_base.filter(|_| job.has_active_wind);
                    let mat_slot = job.surface.material.slot;
                    let tint = job.surface.tint;
                    for row in &job.page.rows {
                        if let Some(xform) = static_row_transform(row.model, job.delta) {
                            let blas = if let Some(wb) = use_page_wind
                                && row.wind_offset != u32::MAX
                                && let Some(&pose) =
                                    wind_map.get(&(job.page.mesh, wb + row.wind_offset))
                            {
                                wind_hits += 1;
                                pose
                            } else {
                                job.blas
                            };
                            needs_coverage |= page_coverage;
                            fixed_opaque &= page_fixed_opaque;
                            slice.tlas[written] = RayInstance {
                                transform: xform,
                                id_and_mask: (base_index + written as u32) | mask_hi,
                                flags,
                                blas: blas.address,
                            };
                            slice.rows[written] = surfaces::Binding {
                                batch: blas.data,
                                material: mat_slot,
                                tint,
                            };
                            written += 1;
                        }
                    }
                }
                Ok((
                    slice.start_rel,
                    written,
                    needs_coverage,
                    fixed_opaque,
                    wind_hits,
                ))
            },
        )?;
        let mut commit_info = Vec::with_capacity(stats.len());
        for (start_rel, written, cov, fixed, hits) in stats {
            *wind_hits_out += hits;
            commit_info.push((start_rel, written, cov, fixed));
        }
        instances.commit_static_tail(base, &commit_info);
    } else {
        for job in &page_jobs {
            let use_page_wind = wind_base.filter(|_| job.has_active_wind);
            for row in &job.page.rows {
                if let Some(xform) = static_row_transform(row.model, job.delta) {
                    let blas = if let Some(wb) = use_page_wind
                        && row.wind_offset != u32::MAX
                        && let Some(&pose) = wind_map.get(&(job.page.mesh, wb + row.wind_offset))
                    {
                        *wind_hits_out += 1;
                        pose
                    } else {
                        job.blas
                    };
                    instances.emit_raw(xform, blas, job.surface);
                }
            }
        }
    }
    Ok(())
}
