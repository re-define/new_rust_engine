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

/// Static blocks come last so they never grow the sparse motion index.
/// Pre-resolve page metadata once, then assemble RayInstance + Binding rows
/// directly from row-major 3×4 StaticRow matrices in parallel across workers.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_static_pages(
    blocks: &crate::static_scene::StaticFrame,
    bottom: &HashMap<AssetId, Blas>,
    wind_map: &HashMap<(AssetId, u32), Blas>,
    wind_base: Option<u32>,
    camera_world_pos: glam::DVec3,
    materials: &dyn Fn(MaterialKey) -> RayMaterial,
    workers: &engine_jobs::WorkerPool,
    instances: &mut Instances,
    wind_hits_out: &mut u32,
) -> Result<()> {
    struct StaticPageJob<'a> {
        page: &'a crate::static_scene::StaticPage,
        blas: Blas,
        delta: glam::Vec3,
        surface: Surface,
    }
    let mut page_jobs = Vec::new();
    let mut static_row_total = 0usize;
    for page in blocks.pages.iter().flat_map(|p| blocks.sources(p)) {
        if let Some(&blas) = bottom.get(&page.mesh) {
            static_row_total += page.rows.len();
            page_jobs.push(StaticPageJob {
                page,
                blas,
                delta: (page.origin - camera_world_pos).as_vec3(),
                surface: Surface {
                    material: materials(MaterialKey::new(page.material)),
                    tint: page.tint,
                    casts: page.cast_shadow,
                },
            });
        }
    }
    if static_row_total >= 512 && page_jobs.len() > 1 && workers.total_slots() > 1 {
        let chunks = workers.try_map_chunks(&page_jobs, |chunk, _| -> Result<_> {
            let cap: usize = chunk.iter().map(|j| j.page.rows.len()).sum();
            let mut tlas = Vec::with_capacity(cap);
            let mut rows = Vec::with_capacity(cap);
            let mut needs_coverage = false;
            let mut fixed_opaque = true;
            let mut wind_hits = 0u32;
            for job in chunk {
                let mask = 2 | u32::from(job.surface.casts);
                let flags = if job.surface.material.cutout {
                    GeometryInstanceFlags::FORCE_NO_OPAQUE.as_raw() << 24
                } else {
                    0
                };
                let page_coverage = job.surface.material.cutout && job.surface.casts;
                let page_fixed_opaque =
                    !job.surface.material.cutout && !job.surface.material.interpreted;
                let use_page_wind = wind_base.filter(|_| job.page.wind);
                for row in &job.page.rows {
                    if let Some(xform) = static_row_transform(row.model, job.delta) {
                        let pose = use_page_wind
                            .filter(|_| row.wind_offset != u32::MAX)
                            .and_then(|base| {
                                wind_map.get(&(job.page.mesh, base + row.wind_offset))
                            });
                        wind_hits += u32::from(pose.is_some());
                        let blas = pose.copied().unwrap_or(job.blas);
                        needs_coverage |= page_coverage;
                        fixed_opaque &= page_fixed_opaque;
                        tlas.push(RayInstance {
                            transform: xform,
                            id_and_mask: mask << 24,
                            flags,
                            blas: blas.address,
                        });
                        rows.push(surfaces::Binding {
                            batch: blas.data,
                            material: job.surface.material.slot,
                            tint: job.surface.tint,
                        });
                    }
                }
            }
            Ok((tlas, rows, needs_coverage, fixed_opaque, wind_hits))
        })?;
        for (tlas_chunk, rows_chunk, cov, fixed, hits) in chunks {
            *wind_hits_out += hits;
            instances.extend_static_chunk(tlas_chunk, rows_chunk, cov, fixed);
        }
    } else {
        for job in &page_jobs {
            let use_page_wind = wind_base.filter(|_| job.page.wind);
            for row in &job.page.rows {
                if let Some(xform) = static_row_transform(row.model, job.delta) {
                    let pose = use_page_wind
                        .filter(|_| row.wind_offset != u32::MAX)
                        .and_then(|base| wind_map.get(&(job.page.mesh, base + row.wind_offset)));
                    *wind_hits_out += u32::from(pose.is_some());
                    instances.emit_raw(xform, pose.copied().unwrap_or(job.blas), job.surface);
                }
            }
        }
    }
    Ok(())
}
