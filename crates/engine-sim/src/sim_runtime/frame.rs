use super::*;
use engine_render_api::SnapshotExtensions;

type ComposePackets<'a> =
    dyn FnMut(&SimRuntime, &StreamingStats, &mut SnapshotExtensions) -> Result<()> + 'a;

fn record_frame_trace(trace: &crate::Trace, frame: &Frame<'_>) {
    let tr = trace.frame(frame.ctx.time.frame_id);
    if let Some(q) = frame.query_stamp {
        tr.step(q.steps.last_step)
            .mark("Physics", "QueryReady", &[("source_frame", q.frame_id)]);
    }
    if let Some(sim) = frame.simulation_stamp {
        tr.step(sim.steps.last_step).mark(
            "Physics",
            "Consume",
            &[("source_frame", sim.submission_frame)],
        );
    }
    let stream_stats = frame.stream;
    tr.mark(
        "World",
        "Streaming",
        &[
            ("activated", stream_stats.activated_chunks.into()),
            ("loaded", stream_stats.loaded_chunks.into()),
            ("unloaded", stream_stats.unloaded_blueprints.into()),
            ("skipped", stream_stats.skipped_updates.into()),
            ("fast_geo_pages", stream_stats.fast_geo_pages.into()),
            ("hlod_visible", stream_stats.hlod_visible_pages.into()),
            ("hlod_prewarm", stream_stats.hlod_prewarm_pages.into()),
            ("deferred", stream_stats.deferred_transitions.into()),
        ],
    );
}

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
    pub(super) selected_entity: Option<EntityId>,
    pub(super) use_scene_camera: bool,
    pub(super) recycled_buffers: SnapshotBuffers,
    pub(super) prepare_camera: &'a mut dyn FnMut(&mut CameraSnapshot, u64),
    compose: Option<&'a mut ComposePackets<'a>>,
}

impl<'a> Frame<'a> {
    pub(super) fn new(
        ctx: SystemContext,
        camera: &'a CameraSnapshot,
        mut physics: PhysicsInputBuffer,
        selected_entity: Option<EntityId>,
        use_scene_camera: bool,
        recycled_buffers: SnapshotBuffers,
        prepare_camera: &'a mut dyn FnMut(&mut CameraSnapshot, u64),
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
            selected_entity,
            use_scene_camera,
            recycled_buffers,
            prepare_camera,
            compose: None,
        }
    }
}

impl SimRuntime {
    fn run_world(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let batches = self.world_graph.frame_batches(&self.systems)?;
        let trace = self.workers.trace.clone();
        let tr = trace.frame(frame.ctx.time.frame_id);
        let mut start = Instant::now();
        for batch in batches.iter() {
            let ctx = frame.ctx;
            if batch.len() > 1 {
                self.world_graph
                    .run_shared(batch, &mut self.world, ctx, &self.workers)?;
                let now = Instant::now();
                frame.timings.scene_systems += (now - start).as_secs_f32() * 1000.;
                start = now;
                continue;
            }
            let i = batch[0];
            let name = self.world_graph.node_name(i);
            let _scope = tr.span("World", name);
            let result = if let Some(step) = self.world_graph.node_builtin(i) {
                match step {
                    BuiltinStep::PhysicsReceive => self.receive_physics(frame),
                    BuiltinStep::PhysicsFeedback => self.publish_feedback(frame),
                    BuiltinStep::PhysicsWriteback => self.writeback_physics(frame),
                    BuiltinStep::WorldStreaming => self.stream_world(frame),
                    BuiltinStep::AgentActivity => self.refresh_agents(frame),
                    BuiltinStep::PhysicsBindings => self.bind_bodies(frame),
                    BuiltinStep::SceneQuery => self.sync_queries(frame),
                    BuiltinStep::NpcMover => self.move_agents(frame),
                    BuiltinStep::CharacterQueries => self.sync_query_edits(frame),
                    BuiltinStep::EvaluateAnimation => self.evaluate_animation(frame),
                    BuiltinStep::PhysicalPose => self.publish_poses(frame),
                    BuiltinStep::PhysicsSimulation => self
                        .run_animation_modules(frame, engine_uaf::TickGroup::StartPhysics)
                        .and_then(|()| self.submit_physics(frame))
                        .and_then(|()| {
                            self.run_animation_modules(frame, engine_uaf::TickGroup::DuringPhysics)
                        }),
                    BuiltinStep::AnimationPostPhysics => self
                        .run_animation_modules(frame, engine_uaf::TickGroup::EndPhysics)
                        .and_then(|()| self.finalize_post_physics_animation(frame))
                        .and_then(|()| {
                            self.run_animation_modules(frame, engine_uaf::TickGroup::PostPhysics)
                        }),
                    BuiltinStep::BoneSockets => self.attach_sockets(frame),
                    BuiltinStep::Migration => self.migrate(frame),
                    BuiltinStep::ExtractSnapshot => self.extract_render_snapshot(frame),
                }
            } else {
                self.world_graph.run_non_builtin_node(
                    i,
                    &mut self.world,
                    &mut self.systems,
                    &self.workers,
                    ctx,
                )
            };
            result.with_context(|| format!("World system {name}"))?;
            let now = Instant::now();
            let elapsed = (now - start).as_secs_f32() * 1000.;
            start = now;
            self.world_graph
                .record_node_elapsed(i, elapsed, &mut frame.timings);
        }
        Ok(())
    }

    /// Execute one complete Game-Thread simulation + extraction frame purely on CPU.
    ///
    /// Note: callers (e.g. `EngineRuntime`) must call `world.advance_message_epoch()` once any
    /// downstream consumers have read frame messages, or use [`SimRuntime::step_cpu`] which
    /// advances the epoch automatically.
    pub fn step_frame(
        &mut self,
        camera: CameraSnapshot,
        input: FrameInput,
        opts: SimStepOptions,
        prepare_camera: impl FnMut(&mut CameraSnapshot, u64),
    ) -> Result<SimFrameOutcome> {
        self.step_frame_composed(camera, input, opts, prepare_camera, |_, _, _| Ok(()))
    }

    /// The host contributes its overlay after project extractors and before
    /// light selection and sealing. Message retention follows [`Self::step_frame`].
    pub fn step_frame_composed(
        &mut self,
        camera: CameraSnapshot,
        input: FrameInput,
        opts: SimStepOptions,
        mut prepare_camera: impl FnMut(&mut CameraSnapshot, u64),
        mut compose: impl FnMut(&Self, &StreamingStats, &mut SnapshotExtensions) -> Result<()>,
    ) -> Result<SimFrameOutcome> {
        let gt_start = Instant::now();
        self.validate_systems()?;
        let time = self.clock.advance(input);
        self.workers.set_frame_index(time.frame_id);
        let trace = self.workers.trace.clone();
        let tr = trace.frame(time.frame_id);
        let _game = tr.span("Frame", "Game");
        tr.step(time.steps.last_step).mark(
            "Clock",
            "FramePlan",
            &[("steps", u64::from(time.steps.count))],
        );
        let ctx = SystemContext {
            time,
            step_id: None,
            simulation_origin: self
                .simulation_origin
                .or_else(|| {
                    let actor = self.world.resource::<crate::SceneControls>()?.actor;
                    self.world
                        .component::<MoverComponent>(actor)
                        .map(|m| m.state.position)
                })
                .unwrap_or(camera.world_pos),
        };
        let recycled_physics = self.physics_thread.take_recycled_input();
        let mut frame = Frame::new(
            ctx,
            &camera,
            recycled_physics,
            opts.selected_entity,
            opts.use_scene_camera,
            opts.recycled_buffers,
            &mut prepare_camera,
        );
        frame.compose = Some(&mut compose);
        self.run_world(&mut frame)?;
        if time.input.game_s() > 0.0
            && let Some(timeline) = self.world.resource::<engine_audio::AudioTimeline>()
            && timeline.has_due(time.game_end_s)?
        {
            let due = self
                .world
                .resource_mut::<engine_audio::AudioTimeline>()
                .expect("timeline checked above")
                .drain_due(time.game_end_s)?;
            self.world.send_messages(due);
        }
        if let Some(controls) = self.world.resource_mut::<crate::SceneControls>() {
            controls.finish_frame(time.input.dt() > 0.);
        }
        let snapshot = frame
            .snapshot
            .take()
            .ok_or_else(|| anyhow::anyhow!("ExtractSnapshot did not publish a frame"))?;
        if tr.enabled() {
            record_frame_trace(&trace, &frame);
        }
        let gt_ms = gt_start.elapsed().as_secs_f32() * 1000.0;
        Ok(SimFrameOutcome {
            snapshot,
            time: frame.ctx.time,
            stream: frame.stream,
            timings: frame.timings,
            query_stamp: frame.query_stamp,
            simulation_stamp: frame.simulation_stamp,
            active_npcs: frame.active,
            contacts_this_frame: frame.contacts,
            gt_ms,
        })
    }

    /// Convenience headless pure-CPU tick: recycles previously returned buffers, steps the full
    /// simulation + extraction pipeline, and advances the ECS message retention epoch.
    pub fn step_cpu(
        &mut self,
        camera: CameraSnapshot,
        input: FrameInput,
    ) -> Result<SimFrameOutcome> {
        let recycled_buffers = std::mem::take(&mut self.cpu_recycled_buffers);
        let outcome = self.step_frame(
            camera,
            input,
            SimStepOptions {
                selected_entity: None,
                use_scene_camera: false,
                recycled_buffers,
            },
            |_, _| {},
        )?;
        self.world.advance_message_epoch();
        Ok(outcome)
    }

    pub(super) fn stream_world(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let ctx = frame.ctx;
        let dt = ctx.time.input.view_dt();
        let camera = frame.camera;
        let cam_pos = ctx.simulation_origin;
        engine_world::static_scene::refresh(&mut self.world, &self.assets)?;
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
            let horizon = if self.synchronous_streaming {
                cfg.lookahead_s
            } else {
                self.world.streaming_lookahead_s()
            };
            (delta * f64::from(horizon / dt.max(0.001))).clamp_length_max(f64::from(limit))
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
        engine_world::static_scene::archive::prepare(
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
        // An arena-saturated stream barrier retains the remaining dirty rows
        // until it can apply next frame's budget with all view sources present.
        if frame.stream.deferred_migrations {
            return Ok(());
        }
        let late = self.world.migrate_dirty()?;
        frame.stream.migrations_this_frame += late;
        self.world.last_streaming_stats.migrations_this_frame = frame.stream.migrations_this_frame;
        Ok(())
    }

    pub(super) fn extract_render_snapshot(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let mut camera = frame.camera.clone();
        (frame.prepare_camera)(&mut camera, frame.ctx.time.frame_id);
        if frame.use_scene_camera
            && let Some(controls) = self.world.resource::<crate::SceneControls>()
        {
            (camera.world_pos, camera.target) = controls.view;
        }
        // A late follow camera can cut after the clock plan was issued
        // (for example on respawn). Invalidate this image, not the next one.
        if self
            .world
            .resource::<crate::game::GameFlow>()
            .is_some_and(|flow| flow.camera_cut)
        {
            self.world
                .resource_mut::<crate::game::GameFlow>()
                .unwrap()
                .camera_cut = false;
            frame.ctx.time = self.clock.cut_camera_now();
        }
        let (config, mut extensions) =
            crate::extractor::PreparedFrame::prepare(&mut self.world, frame.ctx.dt(), &camera)
                .project(&camera, self.render_config, &mut self.extractors)?;
        if let Some(compose) = frame.compose.take() {
            compose(self, &frame.stream, &mut extensions)
                .context("composing host frame packets")?;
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
        let snapshot = self
            .extraction_cache
            .extract(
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
                    selected_entity: frame.selected_entity,
                    extensions,
                },
            )
            .finish()?;
        self.render_config = config;
        self.prev_view_proj = cur_vp_unjittered;
        self.prev_camera_world_pos = snapshot.camera.world_pos;
        frame.snapshot = Some(snapshot);
        Ok(())
    }
}
