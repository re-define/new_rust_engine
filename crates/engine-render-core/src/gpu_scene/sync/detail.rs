//! Screen-size transitions for authored FastGeo close-ups. Only the view needs
//! additional rows. Visibility, streaming ownership and ray bindings keep using
//! the same canonical page, including while a detailed mesh is unavailable.
use super::{StaticBindings, SyncAccum, SyncContext};
use crate::gpu_scene::*;
use engine_assets::{MeshDetail, StaticRow};
use glam::Vec3;

fn coverage(row: &StaticRow, detail: &MeshDetail, eye: Vec3, focal: f32) -> u8 {
    let [x, y, z] = row.model;
    let to_eye = eye - Vec3::new(x[3], y[3], z[3]);
    let axis = Vec3::new(x[1], y[1], z[1]);
    let scale_sq = axis.length_squared();
    if scale_sq <= 0. || !scale_sq.is_finite() {
        return 0;
    }
    let t = (to_eye.dot(axis) / scale_sq).clamp(0., detail.height_m);
    let distance_sq = (to_eye - t * axis).length_squared();
    let limit_sq = (focal * detail.feature_m).powi(2) * scale_sq;
    if distance_sq >= limit_sq {
        return 0;
    }
    // Admit the first samples at one projected pixel and reach full
    // coverage at 4/3 pixels. Both meshes use the same 128 screen ranks.
    let u = (4. * (1. - (distance_sq / limit_sq).sqrt())).clamp(0., 1.);
    (128. * u * u * (3. - 2. * u)).round() as u8
}

impl GpuSceneCache {
    pub(super) fn bind_details(
        &mut self,
        ctx: &SyncContext,
        bindings: &mut StaticBindings<'_>,
        pages: &mut [blocks::Block<'_>],
        acc: &mut SyncAccum,
        stats: &mut crate::StaticBlockStats,
    ) -> Result<()> {
        if pages.is_empty() {
            return Ok(());
        }
        let details = bindings.assets.iter::<MeshDetail>();
        if details.is_empty() {
            return Ok(());
        }
        let capacity = Self::MAX_INSTANCES
            .saturating_sub(self.world.sync_entities.len() + stats.rows as usize);
        let mut added = 0;
        let mut depth = 0;
        let mut triangles = 0;
        for block in pages.iter_mut() {
            let page = block.page;
            if !block.binding.dag {
                continue;
            }
            let Some((_, d)) = details.iter().find(|(h, _)| h.id == page.mesh) else {
                continue;
            };
            anyhow::ensure!(
                d.feature_m.is_finite()
                    && d.feature_m > 0.
                    && d.height_m.is_finite()
                    && d.height_m >= 0.
                    && d.mesh.is_valid()
                    && d.mesh != page.mesh,
                "invalid detail for mesh {:?}",
                page.mesh
            );
            let reach = page.radius + ctx.focal_px * d.feature_m * page.max_scale;
            if ctx.cam_wp.distance_squared(page.center) > f64::from(reach).powi(2) {
                continue;
            }
            let eye = (ctx.cam_wp - page.origin).as_vec3();
            let rows: Vec<_> = page
                .rows
                .iter()
                .enumerate()
                .filter_map(|(i, row)| {
                    let rank = coverage(row, d, eye, ctx.focal_px);
                    (rank != 0).then_some((i, rank))
                })
                .collect();
            if rows.is_empty() {
                continue;
            }
            added += rows.len();
            if added > capacity {
                break;
            }
            let Some(mesh) = self.resolve_mesh_l1(d.mesh, page.policy, bindings)? else {
                stats.skipped_transitions = 1;
                added -= rows.len();
                continue;
            };
            let Some(dag) = mesh.dag else {
                stats.skipped_transitions = 1;
                added -= rows.len();
                continue;
            };
            let material = self.resolve_base_material_l1(d.material, bindings.assets)?;
            let binding = blocks::Binding {
                mesh: mesh.mesh_idx,
                material,
                revision: mesh.revision,
                dag: true,
                wind: block.binding.wind,
                ..Default::default()
            };
            depth = depth.max(mesh.bvh_depth);
            triangles += rows.len() as u64 * u64::from(mesh.index_count / 3);
            self.world
                .geom_streaming
                .hint_view(dag, d.feature_m.recip());
            block.detail = Some(Box::new(blocks::DetailRows { binding, rows }));
        }
        if added > capacity {
            // Never leave holes in the source when this frame cannot hold both sides.
            for block in pages {
                block.detail = None;
            }
            stats.skipped_transitions = 1;
            return Ok(());
        }
        stats.rows += added as u32;
        stats.detail_rows = added as u32;
        acc.dag_inst_cnt += added as u32;
        acc.max_bvh_depth = acc.max_bvh_depth.max(depth);
        acc.tri_sum += triangles;
        Ok(())
    }
}
