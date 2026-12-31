//! Integrated Vulkan/GPU regression test suite (detached from `citadel-studio` & `gpui`).

mod gpu_suite {
    pub(crate) mod packages;

    pub(crate) use anyhow::Result;
    pub(crate) use engine_harness::capture::{
        MAX_WARMUP, QUIET, oscillation, settle_view, settled,
    };
    pub(crate) use engine_runtime::FrameInput;
    pub(crate) use engine_runtime::camera::{jitter, make_camera, prime_view};
    pub(crate) use packages::StudioScene;

    /// Keep simulation and skinning probes independent of the active art package.
    pub(crate) fn probe_actor(
        engine: &mut engine_runtime::EngineRuntime,
    ) -> Result<engine_core::EntityId> {
        use engine_runtime::runtime::{AgentBehavior, AgentMotion, AgentUpdate};
        struct Rest;
        impl AgentBehavior for Rest {
            fn update(&mut self, _: AgentUpdate<'_>) -> AgentMotion {
                Default::default()
            }
        }
        let p = glam::DVec3::ZERO;
        let q = glam::Quat::IDENTITY;
        let entity = engine.world.spawn(engine_world::EntitySpawnDesc {
            tags: engine_core::EntityTags::PERSISTENT | engine_core::EntityTags::MOVABLE,
            ..Default::default()
        })?;
        assert!(engine.add_agent(engine_runtime::NpcAgent {
            entity,
            mover: engine_mover::MoverComponent::new(entity, p, q),
            uaf: engine_uaf::UafInstance::new(entity, 1, 0., false),
            mesh_root_rot: q,
            behavior: Box::new(Rest),
            warp_targets: vec![]
        }));
        Ok(entity)
    }

    /// Build a standalone camera for synthetic scenes without a scene package.
    pub(crate) fn standalone_camera(
        [width, height]: [u32; 2],
        world_pos: glam::DVec3,
        target: glam::DVec3,
        hour_of_day: f32,
        sun: glam::Vec3,
    ) -> engine_render_core::CameraSnapshot {
        let sun = sun.normalize();
        engine_render_core::CameraSnapshot {
            world_pos,
            target,
            fov_y_rad: 1.,
            near: 0.1,
            aspect: width as f32 / height as f32,
            width,
            height,
            hour_of_day,
            sun_toward_sky: sun,
            moon_toward_sky: -sun,
            wind_strength: 0.,
            exposure_ev: 0.,
            jitter_ndc: [0.; 2],
        }
    }

    /// Advance `frames` warmup ticks on a fixed camera, reading back only the final frame.
    pub(crate) fn step_warmup(
        engine: &mut engine_runtime::EngineRuntime,
        cam: &engine_render_core::CameraSnapshot,
        phase: &str,
        frames: usize,
    ) -> Result<engine_runtime::FrameOutcome> {
        assert!(frames > 0, "step_warmup requires at least one frame");
        for _ in 1..frames {
            engine.step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?;
        }
        let out = engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)?;
        readback_pixels(&out, engine.reconstruction.output);
        Ok(out)
    }

    /// A synchronous color sample must come from this submission at display resolution.
    /// The separate streaming feedback in the same reply can be several frames older.
    pub(crate) fn readback_pixels(out: &engine_runtime::FrameOutcome, size: [u32; 2]) -> &[u8] {
        let frame = out.time.frame_id;
        let m = &out.metrics;
        assert!(m.fresh_delivery, "stale color reply for frame {frame}");
        assert_eq!(m.frame_id, frame, "wrong color producer");
        assert_eq!([m.width, m.height], size, "wrong extent for frame {frame}");
        let pixels = out.rgba8.as_deref().expect("missing color readback");
        let [w, h] = size.map(|v| v as usize);
        assert_eq!(pixels.len(), w * h * 4, "incomplete RGBA8 frame {frame}");
        pixels
    }

    /// Despawn and drain a list of temporary test entities.
    pub(crate) fn despawn_all(
        world: &mut engine_world::World,
        ids: &mut Vec<engine_core::EntityId>,
    ) {
        for id in ids.drain(..) {
            world.despawn(id);
        }
    }

    /// Return whether a named RDG pass executed (was not skipped) in a captured GPU graph.
    pub(crate) fn pass_ran(nodes: &[engine_core::system_graph::GraphNode], name: &str) -> bool {
        nodes.iter().any(|p| p.name == name && !p.skipped)
    }

    /// Return whether an RDG node declared a read whose resource label starts with `prefix`.
    pub(crate) fn node_reads(node: &engine_core::system_graph::GraphNode, prefix: &str) -> bool {
        node.reads.iter().any(|s| s.starts_with(prefix))
    }

    mod afterlight_world;
    mod blocks;
    mod continuity;
    mod dispatch;
    mod memory_and_shadows;
    mod ndag;
    mod optics;
}
