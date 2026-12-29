//! HLOD representation pages, prewarm VT/NDAG prefetch, residency delta diff, FastGeo pages, and overlap staging.

use super::{StaticBindings, SyncAccum, SyncContext, draw_flags};
use crate::gpu_scene::*;

impl GpuSceneCache {
    pub(super) fn bind_static_blocks<'a>(
        &mut self,
        ctx: &SyncContext,
        snapshot: &'a RenderSnapshot,
        assets: &AssetRegistry,
        workers: &engine_jobs::WorkerPool,
        acc: &mut SyncAccum,
    ) -> Result<(Vec<blocks::Block<'a>>, crate::StaticBlockStats)> {
        let frame = &snapshot.scene.static_frame;
        let mut blocks = Vec::with_capacity(frame.pages.len() + frame.fast_geo_pages.len());
        let mut stats = crate::StaticBlockStats {
            switches: frame.stats.switches,
            skipped_transitions: u32::from(frame.clipped_transitions),
            fallback_pages: frame.fallback_pages,
            ..Default::default()
        };
        let wind = frame.valid_wind(snapshot.scene.skin_matrices.len());

        // Incremental GPU residency tracking for `RepresentationIndex` HLOD warmup gates:
        // mark currently bound HLOD/prewarm pages, then diff once against `resident_page_bits`.
        if snapshot.time.frame_id <= 1 {
            self.world.resident_page_bits.clear();
        }
        let mut max_hlod_id = 0usize;
        for page in frame.pages.iter().chain(&frame.prewarm) {
            max_hlod_id = max_hlod_id.max(page.id as usize + 1);
        }
        let mut bindings = StaticBindings {
            frame,
            assets,
            pending: Some(workers),
        };
        if self.world.resident_page_bits.len() < max_hlod_id {
            self.world.resident_page_bits.resize(max_hlod_id, false);
        }
        self.world.resident_page_frame_mark.clear();
        self.world
            .resident_page_frame_mark
            .resize(self.world.resident_page_bits.len(), false);

        // 1. Bind HLOD / representation pages first so `blocks[0..frame.pages.len()]` matches
        //    `frame.overlap` / `frame.boundary` incoming indices 1:1.
        for page in &frame.pages {
            let Some((mesh, material, two_sided, has_discard, resolved)) =
                self.resolve_static_page(page, &mut bindings)?
            else {
                continue;
            };
            let was_resident = self.world.resident_page_bits[page.id as usize];
            self.world.resident_page_frame_mark[page.id as usize] = true;
            if let Some(dag) = mesh.dag
                && !was_resident
            {
                let delta = (page.center - ctx.cam_wp).as_vec3();
                if delta.dot(ctx.forward) + page.radius > 0. {
                    self.world.geom_streaming.hint_view(
                        dag,
                        ctx.focal_px * page.max_scale / (delta.length() - page.radius).max(0.25),
                    );
                }
            }
            let n = page.rows.len() as u32;
            stats.pages += 1;
            stats.rows += n;
            stats.aggregated_pages += u32::from(page.is_aggregate());
            stats.merged_rows_saved += page.original_rows - n;
            let flags = draw_flags(page.cast_shadow, page.far_shadow, page.wind);
            if mesh.dag.is_some() {
                acc.dag_inst_cnt += n;
                acc.max_bvh_depth = acc.max_bvh_depth.max(mesh.bvh_depth);
            } else {
                stats.indexed_rows += n;
            }
            if page.wind {
                acc.skeletal_foliage_cnt += n;
            }
            acc.tri_sum += u64::from(n) * u64::from(mesh.index_count / 3);
            let binding = blocks::Binding {
                mesh: mesh.mesh_idx,
                material,
                revision: mesh.revision,
                group: acc.indexed.add(&mesh, flags, n, two_sided, has_discard),
                flags,
                dag: mesh.dag.is_some(),
                wind: if page.wind { wind } else { None },
                paired: false,
            };
            blocks.push(blocks::Block {
                page,
                binding,
                resolved,
            });
        }
        let hlod_complete = blocks.len() == frame.pages.len();

        // 1b. Process HLOD prewarm requests (UE 5.10 ScreenPixels + VTRequestedPixels prefetch).
        self.process_prewarm_and_residency_diff(ctx, &mut bindings, &mut stats)?;

        // 2. Bind zero-entity `FastGeoStaticCluster` pages directly into the persistent `Blocks` pool.
        for page in &frame.fast_geo_pages {
            let Some((mesh, material, two_sided, has_discard, resolved)) =
                self.resolve_static_page(page, &mut bindings)?
            else {
                continue;
            };
            let n = page.rows.len() as u32;
            stats.pages += 1;
            stats.rows += n;
            let flags = draw_flags(page.cast_shadow, page.far_shadow, page.wind);
            if mesh.dag.is_some() {
                acc.dag_inst_cnt += n;
                acc.max_bvh_depth = acc.max_bvh_depth.max(mesh.bvh_depth);
            } else {
                stats.indexed_rows += n;
            }
            if page.wind {
                acc.skeletal_foliage_cnt += n;
            }
            acc.tri_sum += u64::from(n) * u64::from(mesh.index_count / 3);
            let binding = blocks::Binding {
                mesh: mesh.mesh_idx,
                material,
                revision: mesh.revision,
                group: acc.indexed.add(&mesh, flags, n, two_sided, has_discard),
                flags,
                dag: mesh.dag.is_some(),
                wind: if page.wind { wind } else { None },
                paired: false,
            };
            blocks.push(blocks::Block {
                page,
                binding,
                resolved,
            });
        }

        // 3. Stage HLOD tree-cut overlap and boundary transitions.
        let prepared_len = self.world.sync_entities.len();
        for masks in [&frame.overlap, &frame.boundary].into_iter().flatten() {
            let capacity = Self::MAX_INSTANCES.saturating_sub(prepared_len + stats.rows as usize);
            let extra = if hlod_complete {
                self.stage_overlap(masks, &mut blocks, &mut acc.indexed, assets, capacity, wind)?
            } else {
                None
            };
            if let Some(extra) = extra {
                let rows = extra.dag_rows + extra.indexed_rows;
                stats.transition_rows += rows;
                stats.rows += rows;
                stats.indexed_rows += extra.indexed_rows;
                acc.dag_inst_cnt += extra.dag_rows;
                acc.max_bvh_depth = acc.max_bvh_depth.max(extra.depth);
                acc.tri_sum += extra.triangles;
            } else {
                stats.skipped_transitions = 1;
            }
        }

        Ok((blocks, stats))
    }

    #[allow(clippy::type_complexity)]
    fn resolve_static_page(
        &mut self,
        page: &Arc<engine_assets::StaticPage>,
        bindings: &mut StaticBindings<'_>,
    ) -> Result<Option<(MeshDrawInfo, u32, bool, bool, Option<blocks::CachedResolve>)>> {
        if let Some((m, mat, ts, hd)) = self.world.instances.blocks.lookup_cached(
            page,
            self.world.mesh_edits,
            self.world.surfaces.pool_edits,
        ) {
            self.touch_mesh_slot(m.mesh_idx);
            self.world.surfaces.touch_slot(mat);
            return Ok(Some((m, mat, ts, hd, None)));
        }
        let Some(mesh) = self.resolve_mesh_l1(page.mesh, page.policy, bindings)? else {
            return Ok(None);
        };
        let material = self.resolve_base_material_l1(page.material, bindings.assets)?;
        let two_sided = mesh.dag.is_none()
            && (!mesh.backface_cullable
                || self.world.surfaces.is_double_sided(material)
                || page.has_mirrored_rows());
        let has_discard = mesh.dag.is_none() && self.world.surfaces.is_cutout(material);
        let res = blocks::CachedResolve {
            mesh_edits: self.world.mesh_edits,
            surface_edits: self.world.surfaces.pool_edits,
            mesh,
            material,
            two_sided,
            has_discard,
        };
        Ok(Some((mesh, material, two_sided, has_discard, Some(res))))
    }

    fn process_prewarm_and_residency_diff(
        &mut self,
        ctx: &SyncContext,
        bindings: &mut StaticBindings<'_>,
        stats: &mut crate::StaticBlockStats,
    ) -> Result<()> {
        let frame = bindings.frame;
        let mut prewarm_vt_px: Vec<f32> = Vec::new();
        let mut prewarm_vt_slots: Vec<u32> = Vec::new();
        for (idx, page) in frame.prewarm.iter().enumerate() {
            let Some(mesh) = self.resolve_mesh_l1(page.mesh, page.policy, bindings)? else {
                continue;
            };
            let mat_slot = self.resolve_base_material_l1(page.material, bindings.assets)?;
            self.world.resident_page_frame_mark[page.id as usize] = true;
            let (screen_px, vt_requested_pixels) = frame
                .prewarm_sizing
                .get(idx)
                .copied()
                .unwrap_or((256.0, 512.0));
            if let Some(dag) = mesh.dag {
                let delta = (page.center - ctx.cam_wp).as_vec3();
                let base = if delta.dot(ctx.forward) + page.radius > 0. {
                    ctx.focal_px * page.max_scale / (delta.length() - page.radius).max(0.25)
                } else {
                    0.0
                };
                let warm_ppu = screen_px / (2.0 * page.radius.max(0.5));
                self.world.geom_streaming.hint_view(dag, base.max(warm_ppu));
            }
            if mat_slot != 0 && vt_requested_pixels > 0.0 {
                let s = mat_slot as usize;
                if s >= prewarm_vt_px.len() {
                    prewarm_vt_px.resize(s + 1, 0.0);
                }
                if prewarm_vt_px[s] == 0.0 {
                    prewarm_vt_slots.push(mat_slot);
                }
                if vt_requested_pixels > prewarm_vt_px[s] {
                    prewarm_vt_px[s] = vt_requested_pixels;
                }
            }
            stats.warmed_pages += 1;
        }
        for mat_slot in prewarm_vt_slots {
            let vt_px = prewarm_vt_px[mat_slot as usize];
            if let Some(textures) = self.world.surfaces.textures_for_slot(mat_slot).copied() {
                for (tex_id, usage) in textures {
                    if tex_id.is_valid() {
                        self.world.vt.prefetch_for_pixels(tex_id, usage, vt_px);
                    }
                }
            }
        }

        // Diff HLOD page residency bits against the previous frame so RT transmits only
        // delta `(entered, exited)` IDs instead of cloning 15,000 IDs every frame.
        self.world.resident_static_entered.clear();
        self.world.resident_static_exited.clear();
        for (id, (prev, &curr)) in self
            .world
            .resident_page_bits
            .iter_mut()
            .zip(self.world.resident_page_frame_mark.iter())
            .enumerate()
        {
            if *prev != curr {
                *prev = curr;
                if curr {
                    self.world.resident_static_entered.push(id as u32);
                } else {
                    self.world.resident_static_exited.push(id as u32);
                }
            }
        }
        Ok(())
    }
}
