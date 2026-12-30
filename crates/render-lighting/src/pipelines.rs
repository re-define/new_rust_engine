//! Crate-local shaders and lazily compiled subsystem pipeline bundles for `render-lighting`.
//! Split into 6 independent lazy bundles (`SkyGtaoPipelines`, `DirectPipelines`,
//! `WorldCachePipelines`, `Gi12Pipelines`, `RadiancePipelines`, `IrradianceFieldPipelines`)
//! so default `Gi12` mode never compiles the 15 `IrradianceField` shaders.

pub(crate) mod shaders {
    include!(concat!(env!("OUT_DIR"), "/compiled_shaders.rs"));
}

/// Select a pure RayQuery traversal or shadow pipeline from scene cutout capabilities.
#[inline]
pub(crate) fn select_ray_traversal_pipeline(
    rays: &engine_render_core::ray_scene::RayScene,
    fixed_opaque: engine_rhi::PipelineHandle,
    no_cutout_vm: engine_rhi::PipelineHandle,
    full: engine_rhi::PipelineHandle,
) -> engine_rhi::PipelineHandle {
    if rays.opaque_geometry() {
        fixed_opaque
    } else if !rays.has_interpreted_cutout() {
        no_cutout_vm
    } else {
        full
    }
}

engine_render_core::define_compute_pipelines! {
    pub(crate) struct SkyGtaoPipelines {
        compute {
            sky_transmittance => shaders::SKY_TRANSMITTANCE_COMP,
            sky_multiscatter => shaders::SKY_MULTISCATTER_COMP,
            cloud_field => shaders::CLOUD_FIELD_COMP,
            sky_view => shaders::SKY_VIEW_COMP,
            sky_aerial => shaders::SKY_AERIAL_COMP,
            sky_ibl_sh => shaders::SKY_IBL_SH_COMP,
            sky_ibl_prefilter => shaders::SKY_IBL_PREFILTER_COMP,
            gtao => shaders::GTAO_COMP,
            gtao_blur => shaders::GTAO_BLUR_COMP,
        }
    }
}

engine_render_core::define_compute_pipelines! {
    pub(crate) struct DirectPipelines {
        compute {
            light_grid_cull => shaders::LIGHT_GRID_CULL_COMP,
            world_light_grid => shaders::WORLD_LIGHT_GRID_COMP,
            world_occluders => shaders::WORLD_OCCLUDERS_COMP,
            occlusion_scan => shaders::OCCLUSION_SCAN_COMP,
            occlusion_scan_y => shaders::OCCLUSION_SCAN_Y_COMP,
            occlusion_scan_z => shaders::OCCLUSION_SCAN_Z_COMP,
            filter_light_visibility => shaders::FILTER_LIGHT_VISIBILITY_COMP,
            temporal_direct => shaders::TEMPORAL_DIRECT_COMP,
            spatial_direct => shaders::SPATIAL_DIRECT_COMP,
            mega_generate => shaders::MEGA_GENERATE_COMP,
            mega_visibility => shaders::MEGA_VISIBILITY_COMP,
            lighting_direct => shaders::LIGHTING_DIRECT_COMP,
        }
        rays {
            mega_visibility_rt => shaders::MEGA_VISIBILITY_RT_COMP,
            mega_visibility_fixed_rt => shaders::MEGA_VISIBILITY_FIXED_RT_COMP,
            mega_visibility_no_vm_rt => shaders::MEGA_VISIBILITY_NO_VM_RT_COMP,
            mega_visibility_screen_rt => shaders::MEGA_VISIBILITY_SCREEN_RT_COMP,
            lighting_rt => shaders::LIGHTING_RT_COMP,
        }
    }
}

engine_render_core::define_compute_pipelines! {
    pub(crate) struct WorldCachePipelines {
        compute {
            wc_begin => shaders::WC_BEGIN_COMP,
            wc_retire => shaders::WC_RETIRE_COMP,
            wc_defrag => shaders::WC_DEFRAG_COMP,
            wc_propagate => shaders::WC_PROPAGATE_COMP,
            wc_resolve => shaders::WC_RESOLVE_COMP,
            wc_place => shaders::WC_PLACE_COMP,
            wc_direct => shaders::WC_DIRECT_COMP,
        }
        rays {
            wc_place_rt => shaders::WC_PLACE_RT_COMP,
            wc_fixed_place_rt => shaders::WC_FIXED_PLACE_RT_COMP,
            wc_no_vm_place_rt => shaders::WC_NO_VM_PLACE_RT_COMP,
            wc_direct_rt => shaders::WC_DIRECT_RT_COMP,
        }
    }
}

engine_render_core::define_compute_pipelines! {
    pub(crate) struct Gi12Pipelines {
        compute {
            gi_place => shaders::GI_PLACE_COMP,
            gi_mark => shaders::GI_MARK_COMP,
            gi_spawn => shaders::GI_SPAWN_COMP,
            gi_brdf => shaders::GI_BRDF_COMP,
            gi_schedule => shaders::GI_SCHEDULE_COMP,
            gi_bin_count => shaders::GI_BIN_COUNT_COMP,
            gi_bin_prefix => shaders::GI_BIN_PREFIX_COMP,
            gi_bin_scatter => shaders::GI_BIN_SCATTER_COMP,
            gi_eval_far => shaders::GI_EVAL_FAR_COMP,
            gi_scatter => shaders::GI_SCATTER_COMP,
            gi_filter_integrate => shaders::GI_FILTER_INTEGRATE_COMP,
            gi_trace => shaders::GI_TRACE_COMP,
            gi_filter => shaders::GI_FILTER_COMP,
            gi_resolve => shaders::GI_RESOLVE_COMP,
        }
        rays {
            gi_trace_primary => shaders::GI_TRACE_PRIMARY_COMP,
            gi_trace_primary_fixed => shaders::GI_TRACE_PRIMARY_FIXED_COMP,
            gi_trace_primary_no_vm => shaders::GI_TRACE_PRIMARY_NO_VM_COMP,
            gi_trace_resume => shaders::GI_TRACE_RESUME_COMP,
            gi_trace_resume_fixed => shaders::GI_TRACE_RESUME_FIXED_COMP,
            gi_trace_resume_no_vm => shaders::GI_TRACE_RESUME_NO_VM_COMP,
            gi_trace_bounce => shaders::GI_TRACE_BOUNCE_COMP,
            gi_trace_bounce_fixed => shaders::GI_TRACE_BOUNCE_FIXED_COMP,
            gi_trace_bounce_no_vm => shaders::GI_TRACE_BOUNCE_NO_VM_COMP,
            gi_decode_hits => shaders::GI_DECODE_HITS_COMP,
            gi_decode_hits_no_vm => shaders::GI_DECODE_HITS_NO_VM_COMP,
            gi_rt => shaders::GI_RT_COMP,
            gi_fixed_rt => shaders::GI_FIXED_RT_COMP,
            gi_shade_rt => shaders::GI_SHADE_RT_COMP,
            gi_fixed_shade_rt => shaders::GI_FIXED_SHADE_RT_COMP,
        }
    }
}

engine_render_core::define_compute_pipelines! {
    pub(crate) struct RadiancePipelines {
        compute {
            rc_begin => shaders::RC_BEGIN_COMP,
            rc_mark => shaders::RC_MARK_COMP,
            rc_rank => shaders::RC_RANK_COMP,
            rc_budget => shaders::RC_BUDGET_COMP,
            rc_compact => shaders::RC_COMPACT_COMP,
            rc_scatter => shaders::RC_SCATTER_COMP,
            rc_tiles => shaders::RC_TILES_COMP,
            rc_filter => shaders::RC_FILTER_COMP,
        }
        rays {
            rc_trace_rays => shaders::RC_TRACE_RAYS_COMP,
            rc_fixed_trace_rays => shaders::RC_FIXED_TRACE_RAYS_COMP,
            rc_no_vm_trace_rays => shaders::RC_NO_VM_TRACE_RAYS_COMP,
            rc_decode_hits => shaders::RC_DECODE_HITS_COMP,
            rc_no_vm_decode_hits => shaders::RC_NO_VM_DECODE_HITS_COMP,
            rc_shade_hits => shaders::RC_SHADE_HITS_COMP,
        }
    }
}

engine_render_core::define_compute_pipelines! {
    pub(crate) struct IrradianceFieldPipelines {
        compute {
            field_begin => shaders::FIELD_BEGIN_COMP,
            field_mark => shaders::FIELD_MARK_COMP,
            field_rank => shaders::FIELD_RANK_COMP,
            field_budget => shaders::FIELD_BUDGET_COMP,
            field_compact => shaders::FIELD_COMPACT_COMP,
            field_relocate => shaders::FIELD_RELOCATE_COMP,
            field_tiles => shaders::FIELD_TILES_COMP,
            field_filter => shaders::FIELD_FILTER_COMP,
            field_integrate => shaders::FIELD_INTEGRATE_COMP,
            field_occlusion => shaders::FIELD_OCCLUSION_COMP,
            field_interpolate => shaders::FIELD_INTERPOLATE_COMP,
            field_resolve => shaders::FIELD_RESOLVE_COMP,
        }
        rays {
            field_trace_rays => shaders::FIELD_TRACE_RAYS_COMP,
            field_fixed_trace_rays => shaders::FIELD_FIXED_TRACE_RAYS_COMP,
            field_no_vm_trace_rays => shaders::FIELD_NO_VM_TRACE_RAYS_COMP,
            field_decode_hits => shaders::FIELD_DECODE_HITS_COMP,
            field_no_vm_decode_hits => shaders::FIELD_NO_VM_DECODE_HITS_COMP,
            field_shade_hits => shaders::FIELD_SHADE_HITS_COMP,
        }
    }
}
