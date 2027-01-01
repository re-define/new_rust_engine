//! HLOD representation pages, prewarm VT/NDAG prefetch, residency delta diff, FastGeo pages, and overlap staging.

use super::{HlodResidency, StaticBindings, SyncAccum, SyncContext, draw_flags};
use crate::gpu_scene::*;

impl HlodResidency {
    fn begin(&mut self, frame: &engine_assets::StaticFrame, reset: bool) {
        // Replace any undelivered attempt, including a failed directory switch.
        self.reset = reset || !self.directory.matches(&frame.directory);
        self.pending_directory = Some(frame.directory_stamp());
        self.current.clear();
        if !self.reset {
            // Include trailing words so pages removed from the cut produce exits.
            self.current.resize(self.previous.len(), 0);
        }
    }

    fn previous_word(&self, i: usize) -> u64 {
        if self.reset {
            0
        } else {
            self.previous.get(i).copied().unwrap_or(0)
        }
    }

    /// Both the cut and prewarm look up the same delivered residency.
    fn mark(&mut self, id: u32) -> bool {
        let i = (id / 64) as usize;
        let mask = 1u64 << (id % 64);
        if i >= self.current.len() {
            self.current.resize(i + 1, 0);
        }
        self.current[i] |= mask;
        self.previous_word(i) & mask != 0
    }

    fn finish(&self, entered: &mut Vec<u32>, exited: &mut Vec<u32>) {
        entered.clear();
        exited.clear();
        // Visit only changes, in ascending ID order for both delta streams.
        for (i, &new) in self.current.iter().enumerate() {
            let mut changed = self.previous_word(i) ^ new;
            while changed != 0 {
                let bit = changed.trailing_zeros();
                let id = i as u32 * 64 + bit;
                if new & (1u64 << bit) != 0 {
                    entered.push(id);
                } else {
                    exited.push(id);
                }
                changed &= changed - 1;
            }
        }
    }

    fn delivered(&mut self) {
        if let Some(directory) = self.pending_directory.take() {
            self.directory = directory;
            std::mem::swap(&mut self.previous, &mut self.current);
        }
    }
}

impl GpuWorldScene {
    /// Advance the world-wide HLOD baseline once the frame reply reaches the game thread's
    /// channel. Recording an additional viewport or submitting its packet does not advance it.
    pub fn static_feedback_delivered(&mut self) {
        self.hlod_residency.delivered();
    }
}

struct ResolvedStaticPage {
    mesh: MeshDrawInfo,
    material: u32,
    two_sided: bool,
    has_discard: bool,
    cached: Option<blocks::CachedResolve>,
}

fn push_static_block<'a>(
    page: &'a Arc<engine_assets::StaticPage>,
    resolved: ResolvedStaticPage,
    wind: Option<(u32, u32)>,
    acc: &mut SyncAccum,
    stats: &mut crate::StaticBlockStats,
    blocks: &mut Vec<blocks::Block<'a>>,
) {
    let n = page.rows.len() as u32;
    stats.pages += 1;
    stats.rows += n;
    let flags = draw_flags(page.cast_shadow, page.far_shadow, page.wind)
        | (u32::from(page.foliage.map_or(0, |f| f.canopy_height_m))
            << crate::layout::instance_flags::INST_CANOPY_HEIGHT_SHIFT);
    if resolved.mesh.dag.is_some() {
        acc.dag_inst_cnt += n;
        acc.max_bvh_depth = acc.max_bvh_depth.max(resolved.mesh.bvh_depth);
    } else {
        stats.indexed_rows += n;
    }
    if page.wind {
        acc.skeletal_foliage_cnt += n;
    }
    acc.tri_sum += u64::from(n) * u64::from(resolved.mesh.index_count / 3);
    let binding = blocks::Binding {
        mesh: resolved.mesh.mesh_idx,
        material: resolved.material,
        revision: resolved.mesh.revision,
        group: acc.indexed.add(
            &resolved.mesh,
            flags,
            n,
            resolved.two_sided,
            resolved.has_discard,
        ),
        flags,
        dag: resolved.mesh.dag.is_some(),
        wind: if page.wind { wind } else { None },
        paired: false,
    };
    blocks.push(blocks::Block {
        page,
        binding,
        resolved: resolved.cached,
    });
}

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

        self.world
            .hlod_residency
            .begin(frame, snapshot.time.frame_id <= 1);
        let mut bindings = StaticBindings {
            frame,
            assets,
            pending: Some(workers),
        };

        // 1. Bind HLOD / representation pages first so `blocks[0..frame.pages.len()]` matches
        //    `frame.overlap` / `frame.boundary` incoming indices 1:1.
        for page in &frame.pages {
            let Some(resolved) = self.resolve_static_page(page, &mut bindings)? else {
                continue;
            };
            let was_resident = self.world.hlod_residency.mark(page.id);
            if let Some(dag) = resolved.mesh.dag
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
            stats.aggregated_pages += u32::from(page.is_aggregate());
            stats.merged_rows_saved += page.original_rows - page.rows.len() as u32;
            push_static_block(page, resolved, wind, acc, &mut stats, &mut blocks);
        }
        let hlod_complete = blocks.len() == frame.pages.len();

        // 1b. Process HLOD prewarm requests (UE 5.10 ScreenPixels + VTRequestedPixels prefetch).
        self.process_prewarm_and_residency_diff(ctx, &mut bindings, &mut stats)?;

        // 2. Bind zero-entity `FastGeoStaticCluster` pages directly into the persistent `Blocks` pool.
        for page in &frame.fast_geo_pages {
            let Some(resolved) = self.resolve_static_page(page, &mut bindings)? else {
                continue;
            };
            if let Some(f) = page.foliage {
                // Retain the ray resources without creating a second draw or shadow caster.
                anyhow::ensure!(
                    self.resolve_mesh_l1(f.ray_mesh, page.policy, &mut bindings)?
                        .is_some(),
                    "missing foliage ray mesh {:?} for {:?}",
                    f.ray_mesh,
                    page.mesh
                );
                self.resolve_base_material_l1(f.ray_material, assets)?;
            }
            push_static_block(page, resolved, wind, acc, &mut stats, &mut blocks);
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

    fn resolve_static_page(
        &mut self,
        page: &Arc<engine_assets::StaticPage>,
        bindings: &mut StaticBindings<'_>,
    ) -> Result<Option<ResolvedStaticPage>> {
        if let Some((mesh, material, two_sided, has_discard)) = self
            .world
            .instances
            .blocks
            .lookup_cached(page, self.world.mesh_edits, &self.world.surfaces)
        {
            self.touch_mesh_slot(mesh.mesh_idx);
            self.world.surfaces.touch_slot(material);
            return Ok(Some(ResolvedStaticPage {
                mesh,
                material,
                two_sided,
                has_discard,
                cached: None,
            }));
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
        let cached = blocks::CachedResolve {
            mesh_edits: self.world.mesh_edits,
            material_revision: self.world.surfaces.binding_revision(material),
            mesh,
            material,
            two_sided,
            has_discard,
        };
        Ok(Some(ResolvedStaticPage {
            mesh,
            material,
            two_sided,
            has_discard,
            cached: Some(cached),
        }))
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
            self.world.hlod_residency.mark(page.id);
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

        let world = &mut self.world;
        world.hlod_residency.finish(
            &mut world.resident_static_entered,
            &mut world.resident_static_exited,
        );
        Ok(())
    }
}

#[test]
fn hlod_residency_retries_from_the_last_delivered_cut() {
    let directory = engine_assets::StaticFrame::default();
    let mut pages = HlodResidency::default();
    let (mut entered, mut exited) = (Vec::new(), Vec::new());
    pages.begin(&directory, false);
    pages.mark(1);
    pages.finish(&mut entered, &mut exited);
    assert_eq!(entered, [1]);
    pages.delivered();

    // Recording or submission fails after binding. No reply reaches the game thread.
    pages.begin(&directory, false);
    pages.mark(65);
    pages.finish(&mut entered, &mut exited);

    // A retry still owes both deltas relative to the delivered page 1.
    pages.begin(&directory, false);
    assert!(!pages.mark(65));
    pages.finish(&mut entered, &mut exited);
    assert_eq!(entered, [65]);
    assert_eq!(exited, [1]);
    pages.delivered();

    // A failed switch must not erase the old directory's baseline or leak exits into the new one.
    let replacement = engine_assets::StaticFrame {
        directory: Vec::new().into(),
        ..Default::default()
    };
    pages.begin(&replacement, false);
    assert!(!pages.mark(65));
    pages.finish(&mut entered, &mut exited);
    assert_eq!(entered, [65]);
    assert!(exited.is_empty());
    pages.begin(&directory, false);
    assert!(pages.mark(65));
    pages.finish(&mut entered, &mut exited);
    assert!(entered.is_empty() && exited.is_empty());
}

#[test]
fn hlod_residency_matches_ordered_sets_across_word_boundaries_and_reloads() {
    use std::collections::BTreeSet;
    let mut pages = HlodResidency::default();
    let (mut entered, mut exited) = (Vec::new(), Vec::new());
    let mut old = BTreeSet::new();
    // Installing a new catalog during continuous playback must re-announce
    // the same numeric page ID, even without a frame counter reset.
    let mut directory = engine_assets::StaticFrame::default();
    for frame in 2..=3 {
        directory.directory = Vec::new().into();
        pages.begin(&directory, frame <= 1);
        assert!(
            !pages.mark(64),
            "stale directory residency at frame {frame}"
        );
        pages.finish(&mut entered, &mut exited);
        assert_eq!(entered, [64]);
        assert!(exited.is_empty());
        pages.delivered();
    }
    for (reset, ids) in [
        (true, &[128, 63, 0, 64, 63][..]),
        (false, &[64, 127, 63, 64, 4096][..]),
        (false, &[4096, 0, 64][..]),
        (true, &[64][..]),
        (false, &[][..]),
        (false, &[4096][..]),
    ] {
        pages.begin(&directory, reset);
        if reset {
            old.clear();
        }
        for &id in ids {
            assert_eq!(pages.mark(id), old.contains(&id));
        }
        let new = ids.iter().copied().collect::<BTreeSet<_>>();
        pages.finish(&mut entered, &mut exited);
        assert!(entered.iter().eq(new.difference(&old)));
        assert!(exited.iter().eq(old.difference(&new)));
        pages.delivered();
        old = new;
    }
}
