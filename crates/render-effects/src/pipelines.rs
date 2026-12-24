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
    pub reflections_classify: PipelineHandle,
    pub transmission: PipelineHandle,
    pub transmission_classify: PipelineHandle,
    pub reflections_composite: PipelineHandle,
    pub sky_effects: PipelineHandle,
    pub reflections_rt_trace: PipelineHandle,
    pub resampled_reflections_rt_trace: PipelineHandle,
    pub reflections_rt_shade: PipelineHandle,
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
                ("reflections_classify", shaders::REFLECTIONS_CLASSIFY_COMP),
                ("transmission", shaders::TRANSMISSION_COMP),
                ("transmission_classify", shaders::TRANSMISSION_CLASSIFY_COMP),
                ("reflections_composite", shaders::REFLECTIONS_COMPOSITE_COMP),
                ("sky_effects", shaders::SKY_EFFECTS_COMP),
            ];
            if rays {
                programs.extend([
                    ("reflections_rt_trace", shaders::REFLECTIONS_RT_TRACE_COMP),
                    (
                        "restir_reflections_rt_trace",
                        shaders::RESTIR_REFLECTIONS_RT_TRACE_COMP,
                    ),
                    ("reflections_rt_shade", shaders::REFLECTIONS_RT_SHADE_COMP),
                    ("transmission_rt", shaders::TRANSMISSION_RT_COMP),
                ]);
            }
            let h = reg.compile_compute_batch(env.workers, &programs)?;
            let (
                reflections_rt_trace,
                resampled_reflections_rt_trace,
                reflections_rt_shade,
                transmission_rt,
            ) = if rays {
                (h[10], h[11], h[12], h[13])
            } else {
                (
                    PipelineHandle::null(),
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
                reflections_classify: h[5],
                transmission: h[6],
                transmission_classify: h[7],
                reflections_composite: h[8],
                sky_effects: h[9],
                reflections_rt_trace,
                resampled_reflections_rt_trace,
                reflections_rt_shade,
                transmission_rt,
            })
        })
    }
}
