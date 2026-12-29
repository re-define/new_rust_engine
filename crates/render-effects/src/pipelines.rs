//! Crate-local shaders and lazily compiled subsystem pipeline bundles for `render-effects`.
//! Split into 5 independent lazy bundles (`SkyEffectsPipelines`, `ReflectionsPipelines`,
//! `TransmissionPipelines`, `ParticlesPipelines`, `NiagaraPipelines`) so scenes without Niagara
//! or PCG particles compile zero unused effect pipelines.

use anyhow::{Context, Result};
use engine_render_core::RenderContext;
use engine_rhi::{
    ColorBlendAttachment, CompareOp, CullMode, Format, FrontFace, GraphicsPipelineDesc,
    GraphicsShaderStages, PipelineHandle, PolygonMode, SampleCount,
};
use std::sync::Arc;

pub(crate) mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

engine_render_core::define_compute_pipelines! {
    pub(crate) struct SkyEffectsPipelines {
        compute {
            sky_effects => shaders::SKY_EFFECTS_COMP,
        }
    }
}

engine_render_core::define_compute_pipelines! {
    pub(crate) struct ReflectionsPipelines {
        compute {
            reflections => shaders::REFLECTIONS_COMP,
            resampled_reflections => shaders::RESTIR_REFLECTIONS_COMP,
            reflections_classify => shaders::REFLECTIONS_CLASSIFY_COMP,
            reflections_composite => shaders::REFLECTIONS_COMPOSITE_COMP,
        }
        rays {
            reflections_rt_trace => shaders::REFLECTIONS_RT_TRACE_COMP,
            resampled_reflections_rt_trace => shaders::RESTIR_REFLECTIONS_RT_TRACE_COMP,
            reflections_rt_shade => shaders::REFLECTIONS_RT_SHADE_COMP,
        }
    }
}

engine_render_core::define_compute_pipelines! {
    pub(crate) struct TransmissionPipelines {
        compute {
            transmission => shaders::TRANSMISSION_COMP,
            transmission_classify => shaders::TRANSMISSION_CLASSIFY_COMP,
        }
        rays {
            transmission_rt => shaders::TRANSMISSION_RT_COMP,
        }
    }
}

engine_render_core::define_compute_pipelines! {
    pub(crate) struct ParticlesPipelines {
        compute {
            pcg_points => shaders::PCG_POINTS_COMP,
            particle_splat => shaders::PARTICLE_SPLAT_COMP,
            particle_resolve => shaders::PARTICLE_RESOLVE_COMP,
        }
    }
}

pub(crate) struct NiagaraPipelines {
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
    pub niagara_ribbon_alpha: PipelineHandle,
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

impl NiagaraPipelines {
    pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
        env.gpu_scene.shared.features.get_or_init(|| {
            let reg = &env.gpu_scene.shared.pipeline_registry;
            let h = reg.compile_compute_batch(
                env.workers,
                &[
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
                ],
            )?;

            let hdr_fmt = [Format::R16G16B16A16Sfloat];
            // Preserve `HdrColor.a` (< 0.5 = sky, >= 1.0 = surface + TAA reactivity) on all Niagara draws.
            let alpha_blend = [ColorBlendAttachment::alpha_blend_rgb()];
            let add_blend = [ColorBlendAttachment::additive_rgb()];
            let premul_alpha_blend = [ColorBlendAttachment::premultiplied_alpha_rgb()];
            let (
                niagara_sprite_alpha,
                niagara_sprite_additive,
                niagara_ribbon_additive,
                niagara_ribbon_alpha,
            ) = reg.compile_graphics_batch("render_effects_niagara", |pool| {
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
                let ribbon_alpha = pool
                    .graphics(&hdr_vfx_pipeline_desc(
                        shaders::NIAGARA_RIBBON_VERT,
                        shaders::NIAGARA_RIBBON_FRAG,
                        &premul_alpha_blend,
                        &hdr_fmt,
                    ))
                    .context("niagara_ribbon_alpha")?;
                Ok((sprite_alpha, sprite_add, ribbon_add, ribbon_alpha))
            })?;

            Ok(Self {
                niagara_reset: h[0],
                niagara_spawn: h[1],
                niagara_clear_indirect: h[2],
                niagara_finalize_sim_args: h[3],
                niagara_simulate: h[4],
                niagara_alpha_prefix: h[5],
                niagara_alpha_scatter: h[6],
                niagara_sprite_alpha,
                niagara_sprite_additive,
                niagara_ribbon_additive,
                niagara_ribbon_alpha,
            })
        })
    }
}
