//! Crate-local shaders and lazily compiled pipelines for `render-lighting`.

use anyhow::Result;
use engine_render_core::RenderContext;
use engine_rhi::{PipelineHandle, RayTracingBackend};
use std::sync::Arc;

pub(crate) mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

macro_rules! lighting_pipelines {
    (
        compute { $($field:ident => $sym:ident,)* }
        rays { $($ray:ident => $rsym:ident,)* }
    ) => {
        pub(crate) struct LightingPipelines {
            $(pub $field: PipelineHandle,)*
            $(pub $ray: PipelineHandle,)*
        }

        impl LightingPipelines {
            pub(crate) fn get(env: &RenderContext) -> Result<Arc<Self>> {
                env.gpu_scene.features.get_or_init(|| {
                    let rays = env.gpu_scene.device.supports_ray_queries();
                    let mut programs: Vec<(&'static str, &'static [u8])> = vec![
                        $((stringify!($field), shaders::$sym),)*
                    ];
                    if rays {
                        programs.extend([
                            $((stringify!($ray), shaders::$rsym),)*
                        ]);
                    }
                    let handles = env
                        .gpu_scene
                        .pipeline_registry
                        .compile_compute_batch(env.workers, &programs)?;
                    let mut iter = handles.into_iter();
                    Ok(Self {
                        $($field: iter.next().unwrap(),)*
                        $($ray: if rays { iter.next().unwrap() } else { PipelineHandle::null() },)*
                    })
                })
            }
        }
    };
}

lighting_pipelines! {
    compute {
        sky_transmittance => SKY_TRANSMITTANCE_COMP,
        sky_multiscatter => SKY_MULTISCATTER_COMP,
        cloud_field => CLOUD_FIELD_COMP,
        sky_view => SKY_VIEW_COMP,
        sky_aerial => SKY_AERIAL_COMP,
        sky_ibl_sh => SKY_IBL_SH_COMP,
        sky_ibl_prefilter => SKY_IBL_PREFILTER_COMP,
        gtao => GTAO_COMP,
        gtao_blur => GTAO_BLUR_COMP,
        light_grid_cull => LIGHT_GRID_CULL_COMP,
        world_light_grid => WORLD_LIGHT_GRID_COMP,
        wc_begin => WC_BEGIN_COMP,
        wc_retire => WC_RETIRE_COMP,
        wc_defrag => WC_DEFRAG_COMP,
        wc_propagate => WC_PROPAGATE_COMP,
        wc_resolve => WC_RESOLVE_COMP,
        wc_place => WC_PLACE_COMP,
        wc_direct => WC_DIRECT_COMP,
        gi_place => GI_PLACE_COMP,
        gi_mark => GI_MARK_COMP,
        gi_spawn => GI_SPAWN_COMP,
        gi_brdf => GI_BRDF_COMP,
        gi_schedule => GI_SCHEDULE_COMP,
        gi_scatter => GI_SCATTER_COMP,
        gi_integrate => GI_INTEGRATE_COMP,
        rc_begin => RC_BEGIN_COMP,
        rc_mark => RC_MARK_COMP,
        rc_rank => RC_RANK_COMP,
        rc_budget => RC_BUDGET_COMP,
        rc_compact => RC_COMPACT_COMP,
        rc_scatter => RC_SCATTER_COMP,
        rc_tiles => RC_TILES_COMP,
        rc_filter => RC_FILTER_COMP,
        rc_publish => RC_PUBLISH_COMP,
        field_begin => FIELD_BEGIN_COMP,
        field_mark => FIELD_MARK_COMP,
        field_rank => FIELD_RANK_COMP,
        field_budget => FIELD_BUDGET_COMP,
        field_compact => FIELD_COMPACT_COMP,
        field_relocate => FIELD_RELOCATE_COMP,
        field_tiles => FIELD_TILES_COMP,
        field_filter => FIELD_FILTER_COMP,
        field_publish => FIELD_PUBLISH_COMP,
        field_integrate => FIELD_INTEGRATE_COMP,
        field_occlusion => FIELD_OCCLUSION_COMP,
        field_interpolate => FIELD_INTERPOLATE_COMP,
        field_resolve => FIELD_RESOLVE_COMP,
        world_occluders => WORLD_OCCLUDERS_COMP,
        occlusion_scan => OCCLUSION_SCAN_COMP,
        gi_trace => GI_TRACE_COMP,
        gi_filter => GI_FILTER_COMP,
        gi_resolve => GI_RESOLVE_COMP,
        filter_light_visibility => FILTER_LIGHT_VISIBILITY_COMP,
        temporal_direct => TEMPORAL_DIRECT_COMP,
        spatial_direct => SPATIAL_DIRECT_COMP,
        mega_generate => MEGA_GENERATE_COMP,
        mega_visibility => MEGA_VISIBILITY_COMP,
        lighting_direct => LIGHTING_DIRECT_COMP,
    }
    rays {
        wc_place_rt => WC_PLACE_RT_COMP,
        wc_direct_rt => WC_DIRECT_RT_COMP,
        rc_trace_rays => RC_TRACE_RAYS_COMP,
        rc_decode_hits => RC_DECODE_HITS_COMP,
        rc_shade_hits => RC_SHADE_HITS_COMP,
        field_trace_rays => FIELD_TRACE_RAYS_COMP,
        field_decode_hits => FIELD_DECODE_HITS_COMP,
        field_shade_hits => FIELD_SHADE_HITS_COMP,
        mega_visibility_rt => MEGA_VISIBILITY_RT_COMP,
        lighting_rt => LIGHTING_RT_COMP,
        gi_rt => GI_RT_COMP,
        gi_fixed_rt => GI_FIXED_RT_COMP,
        gi_shade_rt => GI_SHADE_RT_COMP,
        gi_fixed_shade_rt => GI_FIXED_SHADE_RT_COMP,
    }
}
