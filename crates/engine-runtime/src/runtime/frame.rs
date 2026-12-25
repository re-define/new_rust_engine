use super::*;
use engine_render_core::RenderSnapshot;
use engine_world::StreamingStats;

/// Only transient products live here. Large allocations are returned via the
/// physics and render replies, or retained in the animation/extraction pools.
pub(super) struct Frame<'a> {
    pub(super) ctx: SystemContext,
    pub(super) camera: &'a CameraSnapshot,
    pub(super) timings: FrameTimings,
    pub(super) stream: StreamingStats,
    pub(super) physics: PhysicsInputBuffer,
    pub(super) active: u32,
    pub(super) contacts: usize,
    pub(super) query_stamp: Option<QueryStamp>,
    pub(super) simulation_stamp: Option<engine_physics::PhysicsStamp>,
    pub(super) query_cursor: physics::QueryCursor,
    pub(super) skins: Vec<Mat4>,
    pub(super) foliage: (Option<u32>, Option<u32>),
    pub(super) snapshot: Option<RenderSnapshot>,
}
impl<'a> Frame<'a> {
    pub(super) fn new(
        ctx: SystemContext,
        camera: &'a CameraSnapshot,
        mut physics: PhysicsInputBuffer,
    ) -> Self {
        physics.clear();
        physics.viewer_origin = Some(ctx.simulation_origin);
        Self {
            ctx,
            camera,
            timings: Default::default(),
            stream: Default::default(),
            physics,
            active: 0,
            contacts: 0,
            query_stamp: None,
            simulation_stamp: None,
            query_cursor: Default::default(),
            skins: vec![],
            foliage: (None, None),
            snapshot: None,
        }
    }
}
impl EngineRuntime {
    pub(super) fn stream_world(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let ctx = frame.ctx;
        let dt = ctx.time.input.view_dt();
        let camera = frame.camera;
        let cam_pos = ctx.simulation_origin;
        engine_render_core::static_scene::refresh(&mut self.world, &self.assets)?;
        let cfg = self.world.config();
        let view = camera.world_pos;
        // Both samples must come from the early view, before LateTransform.
        let delta = view - self.prev_stream_view;
        self.prev_stream_view = view;
        let lens =
            engine_world::StreamView::new(camera.target - view, camera.fov_y_rad, camera.aspect)
                .with_height(camera.height);
        let continuous = !ctx.time.resets_history()
            && dt > 0.
            && delta.length_squared() < f64::from(cfg.chunk_size_m).powi(2);
        let limit = cfg
            .view_coverage
            .map_or(cfg.chunk_size_m, |c| c.prediction_limit_m);
        let lead = if continuous {
            (delta * f64::from(cfg.lookahead_s / dt.max(0.001))).clamp_length_max(f64::from(limit))
        } else {
            DVec3::ZERO
        };
        let sources = engine_world::StreamSources {
            authority: cam_pos,
            view,
            predicted: view + lead,
        };
        let elapsed = continuous.then_some(dt);
        frame.stream = if self.synchronous_streaming {
            self.world.stream_sync_view(sources, lens, elapsed)?
        } else {
            self.world
                .stream_frame_view(sources, lens, ctx.time.frame_id, elapsed)?
        };
        engine_render_core::static_scene::archive::prepare(
            &mut self.world,
            &self.assets,
            ctx.time.frame_id,
            self.synchronous_streaming,
        )?;
        if let Some(higen) = &mut self.higen {
            let forward = (camera.target - view).as_vec3().normalize_or(Vec3::NEG_Z);
            higen.tick(&mut self.world, view, forward);
        }
        Ok(())
    }
    pub(super) fn migrate(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        self.world.propagate_hierarchy_transforms();
        let late = self.world.migrate_dirty()?;
        frame.stream.migrations_this_frame += late;
        self.world.last_streaming_stats.migrations_this_frame = frame.stream.migrations_this_frame;
        Ok(())
    }
    pub(super) fn extract_render_snapshot(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let mut camera = frame.camera.clone();
        self.reconstruction
            .prepare_camera(&mut camera, frame.ctx.time.frame_id);
        if self.use_scene_camera
            && let Some(controls) = self.world.resource::<crate::SceneControls>()
        {
            (camera.world_pos, camera.target) = controls.view;
        }
        // Sync dynamic scene-authored environment resources (e.g. SeasonController) onto RenderConfig.
        if let Some(&ws) = self.world.resource::<engine_assets::GpuWorldSurfaceParams>() {
            self.render_config.world_surface = ws;
        }
        if let Some(&atmo) = self
            .world
            .resource::<engine_render_core::GpuAtmosphereParams>()
        {
            self.render_config.atmosphere = atmo;
        }
        if let Some(&styl) = self
            .world
            .resource::<engine_render_core::GpuStylizedParams>()
        {
            self.render_config.stylized = styl;
        }
        if let Some(mut vfx) = self.world.remove_resource::<engine_vfx::VfxWorld>() {
            vfx.sync_attached_instances(|entity| {
                let pos = self.world.world_position(entity)?;
                let rot = self.world.get_row(entity)?.transform.rot();
                Some((pos, rot))
            });
            vfx.sample_attached_ribbons(|entity| {
                let pos = self.world.world_position(entity)?;
                let rot = self.world.get_row(entity)?.transform.rot();
                Some((pos, rot))
            });
            let packet = vfx.tick_and_compile(frame.ctx.dt(), camera.world_pos);
            self.world.insert_resource(vfx);
            self.world.insert_resource(packet);
        }
        if let Some(mut rvt) = self.world.remove_resource::<engine_render_core::RvtWorld>() {
            let packet = rvt.drain_frame_packet(camera.world_pos);
            self.world.insert_resource(rvt);
            self.world.insert_resource(packet);
        }
        let (foliage_skin_base, prev_foliage_skin_base) = frame.foliage;
        let entity_skin_slices = &self.animation.publication.current;
        let entity_prev_skin_slices = &self.animation.publication.previous;
        let skin_matrices = std::mem::take(&mut frame.skins);
        let cur_vp_unjittered = camera.proj_matrix_unjittered() * camera.view_matrix();
        let prev_vp = if frame.ctx.time.resets_history() {
            cur_vp_unjittered
        } else {
            let cam_delta = (camera.world_pos - self.prev_camera_world_pos).as_vec3();
            self.prev_view_proj * Mat4::from_translation(cam_delta)
        };
        let snapshot = self.extraction_cache.extract(
            &self.world,
            &self.assets,
            SnapshotInput {
                time: frame.ctx.time,
                camera,
                prev_view_proj: prev_vp,
                entity_skin_slices,
                entity_prev_skin_slices,
                foliage_skin_base,
                prev_foliage_skin_base,
                skin_matrices,
                selected_entity: self.selected_entity,
            },
        );
        self.prev_view_proj = cur_vp_unjittered;
        self.prev_camera_world_pos = snapshot.camera.world_pos;
        frame.snapshot = Some(snapshot);
        Ok(())
    }
}
