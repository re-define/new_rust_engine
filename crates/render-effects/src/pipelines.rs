//! Crate-local shaders and lazily compiled pipelines for `render-effects`.

use anyhow::Result;
use engine_render_core::RenderContext;
use engine_rhi::{PipelineHandle, RayTracingBackend};
use std::sync::Arc;

mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

pub(crate) struct EffectsPipelines {
    pub pcg_points: PipelineHandle,
    pub particle_splat: PipelineHandle,
    pub particle_resolve: PipelineHandle,
    pub reflections: PipelineHandle,
    pub resampled_reflections: PipelineHandle,
    pub transmission: PipelineHandle,
    pub reflections_composite: PipelineHandle,
    pub sky_effects: PipelineHandle,
    pub reflections_rt: PipelineHandle,
    pub resampled_reflections_rt: PipelineHandle,
    pub transmission_rt: PipelineHandle,
}

impl EffectsPipelines {
    pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.features.get_or_init(|| {
            let reg = &env.gpu_scene.pipeline_registry;
            let rays = env.gpu_scene.device.supports_ray_queries();
            let mut programs: Vec<(&'static str, &'static [u8])> = vec![
                ("pcg_points", shaders::PCG_POINTS_COMP),
                ("particle_splat", shaders::PARTICLE_SPLAT_COMP),
                ("particle_resolve", shaders::PARTICLE_RESOLVE_COMP),
                ("reflections", shaders::REFLECTIONS_COMP),
                ("restir_reflections", shaders::RESTIR_REFLECTIONS_COMP),
                ("transmission", shaders::TRANSMISSION_COMP),
                ("reflections_composite", shaders::REFLECTIONS_COMPOSITE_COMP),
                ("sky_effects", shaders::SKY_EFFECTS_COMP),
            ];
            if rays {
                programs.extend([
                    ("reflections_rt", shaders::REFLECTIONS_RT_COMP),
                    ("restir_reflections_rt", shaders::RESTIR_REFLECTIONS_RT_COMP),
                    ("transmission_rt", shaders::TRANSMISSION_RT_COMP),
                ]);
            }
            let h = reg.compile_compute_batch(env.workers, &programs)?;
            let (reflections_rt, resampled_reflections_rt, transmission_rt) = if rays {
                (h[8], h[9], h[10])
            } else {
                (
                    PipelineHandle::null(),
                    PipelineHandle::null(),
                    PipelineHandle::null(),
                )
            };
            Ok(Self {
                pcg_points: h[0],
                particle_splat: h[1],
                particle_resolve: h[2],
                reflections: h[3],
                resampled_reflections: h[4],
                transmission: h[5],
                reflections_composite: h[6],
                sky_effects: h[7],
                reflections_rt,
                resampled_reflections_rt,
                transmission_rt,
            })
        })
    }
}
