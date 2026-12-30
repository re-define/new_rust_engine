//! Integrated Vulkan/GPU regression test suite (detached from `citadel-studio` & `gpui`).

pub(crate) use engine_harness::camera;

mod gpu_suite {
    pub(crate) mod packages;

    pub(crate) use anyhow::Result;
    pub(crate) use engine_harness::camera::{jitter, make_camera};
    pub(crate) use engine_harness::capture::{
        MAX_WARMUP, QUIET, oscillation, settle_view, settled,
    };
    pub(crate) use engine_runtime::FrameInput;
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
        engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)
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
