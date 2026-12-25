//! Crate-local shaders and lazily compiled pipelines for `render-effects`.

use anyhow::{Context, Result};
use engine_render_core::RenderContext;
use engine_rhi::{
    ColorBlendAttachment, CompareOp, CullMode, Format, FrontFace, GraphicsPipelineDesc,
    GraphicsShaderStages, PipelineHandle, PolygonMode, SampleCount,
};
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
    // UE6 Niagara Compute & HDR Raster pipelines
    pub niagara_reset: PipelineHandle,
    pub niagara_spawn: PipelineHandle,
    pub niagara_clear_indirect: PipelineHandle,
    pub niagara_finalize_sim_args: PipelineHandle,
    pub niagara_simulate: PipelineHandle,
    pub niagara_alpha_prefix: PipelineHandle,
    pub niagara_alpha_scatter: PipelineHandle,
    pub niagara_sprite_alpha: PipelineHandle,
    pub niagara_sprite_additive: PipelineHandle,
    pub niagara_ribbon_additive: PipelineHandle,
}

fn hdr_vfx_pipeline_desc<'a>(
    vertex: &'a [u8],
    fragment: &'a [u8],
    blend: &'a [ColorBlendAttachment],
    color_formats: &'a [Format],
) -> GraphicsPipelineDesc<'a> {
    GraphicsPipelineDesc {
        stages: GraphicsShaderStages::Vertex {
            vertex,
            fragment: Some(fragment),
        },
        entry_point: "main",
        color_formats,
        color_blends: blend,
        depth_format: Format::Undefined,
        depth_test: false,
        depth_write: false,
        depth_compare: CompareOp::Always,
        cull_mode: CullMode::None,
        front_face: FrontFace::CounterClockwise,
        polygon_mode: PolygonMode::Fill,
        samples: SampleCount::Type1,
        depth_bias: None,
        specialization: &[],
    }
}

impl EffectsPipelines {
    pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.shared.features.get_or_init(|| {
            let reg = &env.gpu_scene.shared.pipeline_registry;
            let rays = env.gpu_scene.supports_ray_queries();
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
                ("niagara_reset", shaders::NIAGARA_RESET_COMP),
                ("niagara_spawn", shaders::NIAGARA_SPAWN_COMP),
                (
                    "niagara_clear_indirect",
                    shaders::NIAGARA_CLEAR_INDIRECT_COMP,
                ),
                (
                    "niagara_finalize_sim_args",
                    shaders::NIAGARA_FINALIZE_SIM_ARGS_COMP,
                ),
                ("niagara_simulate", shaders::NIAGARA_SIMULATE_COMP),
                ("niagara_alpha_prefix", shaders::NIAGARA_ALPHA_PREFIX_COMP),
                ("niagara_alpha_scatter", shaders::NIAGARA_ALPHA_SCATTER_COMP),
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
                (h[17], h[18], h[19], h[20])
            } else {
                (
                    PipelineHandle::null(),
                    PipelineHandle::null(),
                    PipelineHandle::null(),
                    PipelineHandle::null(),
                )
            };

            let hdr_fmt = [Format::R16G16B16A16Sfloat];
            let alpha_blend = [ColorBlendAttachment::alpha_blend()];
            let add_blend = [ColorBlendAttachment::additive()];
            let (niagara_sprite_alpha, niagara_sprite_additive, niagara_ribbon_additive) = reg
                .compile_graphics_batch("render_effects_niagara", |pool| {
                    let sprite_alpha = pool
                        .graphics(&hdr_vfx_pipeline_desc(
                            shaders::NIAGARA_SPRITE_VERT,
                            shaders::NIAGARA_SPRITE_FRAG,
                            &alpha_blend,
                            &hdr_fmt,
                        ))
                        .context("niagara_sprite_alpha")?;
                    let sprite_add = pool
                        .graphics(&hdr_vfx_pipeline_desc(
                            shaders::NIAGARA_SPRITE_VERT,
                            shaders::NIAGARA_SPRITE_FRAG,
                            &add_blend,
                            &hdr_fmt,
                        ))
                        .context("niagara_sprite_additive")?;
                    let ribbon_add = pool
                        .graphics(&hdr_vfx_pipeline_desc(
                            shaders::NIAGARA_RIBBON_VERT,
                            shaders::NIAGARA_RIBBON_FRAG,
                            &add_blend,
                            &hdr_fmt,
                        ))
                        .context("niagara_ribbon_additive")?;
                    Ok((sprite_alpha, sprite_add, ribbon_add))
                })?;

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
                niagara_reset: h[10],
                niagara_spawn: h[11],
                niagara_clear_indirect: h[12],
                niagara_finalize_sim_args: h[13],
                niagara_simulate: h[14],
                niagara_alpha_prefix: h[15],
                niagara_alpha_scatter: h[16],
                reflections_rt_trace,
                resampled_reflections_rt_trace,
                reflections_rt_shade,
                transmission_rt,
                niagara_sprite_alpha,
                niagara_sprite_additive,
                niagara_ribbon_additive,
            })
        })
    }
}
