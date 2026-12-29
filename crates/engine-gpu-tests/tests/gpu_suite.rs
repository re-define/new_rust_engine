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

    mod afterlight_world;
    mod blocks;
    mod continuity;
    mod dispatch;
    mod memory_and_shadows;
    mod ndag;
    mod optics;
}
