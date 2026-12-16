//! Shader selection and capability gates for the default render systems.
use crate::shaders;
use anyhow::{Context, Result};
use ash::vk;
use engine_jobs::WorkerPool;
use engine_rhi_vulkan::{
    BindlessHeap, VulkanDevice,
    pipelines::{
        PipelinePool,
        RasterSource::{Mesh, Vertex},
    },
};
use std::sync::Arc;

type Program = (&'static str, &'static [u8]);

/// Each worker owns the handles it creates, including partial success
/// during unwinding. The returned handles keep the declaration order.
fn compile_programs(
    device: &Arc<VulkanDevice>,
    layout: vk::PipelineLayout,
    workers: &WorkerPool,
    programs: &[Program],
) -> Result<(Vec<PipelinePool>, Vec<vk::Pipeline>)> {
    let mut order: Vec<_> = (0..programs.len()).collect();
    // Large ray and terrain programs dominate cold startup. Interleave
    // by size so a contiguous chunk can't put them all on one worker.
    order.sort_unstable_by_key(|&i| std::cmp::Reverse(programs[i].1.len()));
    let lanes: Vec<_> = (0..workers.total_slots().min(order.len())).collect();
    let groups = workers.try_map_chunks(&lanes, |chunk, _| -> Result<_> {
        let mut pool = PipelinePool::new(device.clone(), layout);
        let mut handles = Vec::new();
        for &lane in chunk {
            for &i in order.iter().skip(lane).step_by(lanes.len()) {
                let (name, code) = programs[i];
                let _span = device.trace.startup().span("ComputePipeline", name);
                let handle = pool.compute(code).with_context(|| name)?;
                handles.push((i, handle));
            }
        }
        Ok((pool, handles))
    })?;
    let mut pipelines = vec![vk::Pipeline::null(); programs.len()];
    let mut owners = Vec::with_capacity(groups.len() + 1);
    for (pool, handles) in groups {
        for (i, handle) in handles {
            pipelines[i] = handle;
        }
        owners.push(pool);
    }
    Ok((owners, pipelines))
}

// The same ordered list supplies the fields, compilation inputs and
// assignments. Unsupported ray pipelines never reach the Vulkan driver.
macro_rules! declare_pipelines {
    (compute { $($field:ident => $program:ident,)* }
     rays { $($ray:ident => $query:ident,)* }
     materials [ $($material:ident,)* ]
     filters [ $($filter:ident,)* ]) => {
        const MATERIAL_BINS: [Program; 6] = [ $((stringify!($material), shaders::$material),)* ];
        const FILTERS: [Program; 3] = [ $((stringify!($filter), shaders::$filter),)* ];

        pub struct RenderPipelines {
            _owners: Vec<PipelinePool>,
            $(pub $field: vk::Pipeline,)*
            $(pub $ray: vk::Pipeline,)*
            pub material_resolve_bins: [vk::Pipeline; 6],
            pub temporal: [vk::Pipeline; 3],
            pub geometry_vis: vk::Pipeline,
            pub shadow_depth: vk::Pipeline,
            pub cluster_mesh: vk::Pipeline,
            pub brick_mesh: vk::Pipeline,
            pub cluster_shadow_mesh: vk::Pipeline,
            pub brick_shadow_mesh: vk::Pipeline,
            pub vsm_raster: vk::Pipeline,
            pub vsm_tri: vk::Pipeline,
            pub vsm_brick: vk::Pipeline,
        }

        impl RenderPipelines {
            pub fn new(device: Arc<VulkanDevice>, bindless: &BindlessHeap, workers: &WorkerPool) -> Result<Self> {
                let rays = device.mega.is_some();
                let mut programs: Vec<Program> = vec![
                    $((stringify!($program), shaders::$program),)*
                ];
                if rays {
                    programs.extend([
                        $((stringify!($query), shaders::$query),)*
                    ]);
                }
                programs.extend(MATERIAL_BINS);
                programs.extend(FILTERS);
                let (mut owners, handles) = compile_programs(
                    &device, bindless.pipeline_layout, workers, &programs,
                )?;
                let mut ordered = handles.into_iter();
                let (pool, raster) = raster_pipelines(device, bindless)?;
                owners.push(pool);
                Ok(Self {
                    _owners: owners,
                    $($field: ordered.next().unwrap(),)*
                    $($ray: if rays { ordered.next().unwrap() } else { vk::Pipeline::null() },)*
                    material_resolve_bins: MATERIAL_BINS.map(|_| ordered.next().unwrap()),
                    temporal: FILTERS.map(|_| ordered.next().unwrap()),
                    geometry_vis: raster.geometry_vis,
                    shadow_depth: raster.shadow_depth,
                    cluster_mesh: raster.cluster_mesh,
                    brick_mesh: raster.brick_mesh,
                    cluster_shadow_mesh: raster.cluster_shadow_mesh,
                    brick_shadow_mesh: raster.brick_shadow_mesh,
                    vsm_raster: raster.vsm_raster,
                    vsm_tri: raster.vsm_tri,
                    vsm_brick: raster.vsm_brick,
                })
            }
        }
    };
}

declare_pipelines! {
    compute {
        gpu_scene_scatter => GPU_SCENE_SCATTER_COMP,
        cull_frustum => CULL_FRUSTUM_COMP,
        hiz_build => HIZ_BUILD_COMP,
        cluster_instances => CLUSTER_INSTANCES_COMP,
        cluster_bvh => CLUSTER_BVH_COMP,
        cluster_occlusion => CLUSTER_OCCLUSION_COMP,
        cluster_soft_rast => CLUSTER_SOFT_RAST_COMP,
        brick_depth_prefix => BRICK_DEPTH_PREFIX_COMP,
        brick_depth_scatter => BRICK_DEPTH_SCATTER_COMP,
        brick_soft_rast => BRICK_SOFT_RAST_COMP,
        material_bin_count => MATERIAL_BIN_COUNT_COMP,
        material_bin_reserve => MATERIAL_BIN_RESERVE_COMP,
        material_bin_scatter => MATERIAL_BIN_SCATTER_COMP,
        vsm_check => VSM_CHECK_COMP,
        vsm_indexed => VSM_INDEXED_COMP,
        vsm_seed => VSM_SEED_COMP,
        vsm_nodes => VSM_NODES_COMP,
        vsm_retry => VSM_RETRY_COMP,
        vsm_cull => VSM_CULL_COMP,
        vsm_clear => VSM_CLEAR_COMP,
        vsm_invalidate => VSM_INVALIDATE_COMP,
        vsm_mark => VSM_MARK_COMP,
        vsm_allocate => VSM_ALLOCATE_COMP,
        vsm_populate => VSM_POPULATE_COMP,
        shadow_mask => SHADOW_MASK_COMP,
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
        wc_propagate => WC_PROPAGATE_COMP,
        wc_resolve => WC_RESOLVE_COMP,
        wc_place => WC_PLACE_COMP,
        wc_direct => WC_DIRECT_COMP,
        gi_place => GI_PLACE_COMP,
        gi_mark => GI_MARK_COMP,
        gi_spawn => GI_SPAWN_COMP,
        gi_schedule => GI_SCHEDULE_COMP,
        gi_resample => GI_RESAMPLE_COMP,
        gi_scatter => GI_SCATTER_COMP,
        gi_integrate => GI_INTEGRATE_COMP,
        rc_begin => RC_BEGIN_COMP,
        rc_mark => RC_MARK_COMP,
        rc_rank => RC_RANK_COMP,
        rc_budget => RC_BUDGET_COMP,
        rc_compact => RC_COMPACT_COMP,
        world_occluders => WORLD_OCCLUDERS_COMP,
        occlusion_scan => OCCLUSION_SCAN_COMP,
        commit_light_guide => COMMIT_LIGHT_GUIDE_COMP,
        reconstruction_guides => RECONSTRUCTION_GUIDES_COMP,
        gi_trace => GI_TRACE_COMP,
        gi_filter => GI_FILTER_COMP,
        gi_resolve => GI_RESOLVE_COMP,
        pcg_points => PCG_POINTS_COMP,
        particle_splat => PARTICLE_SPLAT_COMP,
        particle_resolve => PARTICLE_RESOLVE_COMP,
        filter_light_visibility => FILTER_LIGHT_VISIBILITY_COMP,
        spatial_direct => SPATIAL_DIRECT_COMP,
        mega_generate => MEGA_GENERATE_COMP,
        resample_direct => RESTIR_DIRECT_COMP,
        mega_visibility => MEGA_VISIBILITY_COMP,
        lighting_direct => LIGHTING_DIRECT_COMP,
        denoise_atrous => DENOISE_ATROUS_COMP,
        vol_fog_inject => VOL_FOG_INJECT_COMP,
        vol_fog_integrate => VOL_FOG_INTEGRATE_COMP,
        reflections => REFLECTIONS_COMP,
        resampled_reflections => RESTIR_REFLECTIONS_COMP,
        transmission => TRANSMISSION_COMP,
        reflections_composite => REFLECTIONS_COMPOSITE_COMP,
        sky_effects => SKY_EFFECTS_COMP,
        auto_exposure_hist => AUTO_EXPOSURE_HIST_COMP,
        auto_exposure_adapt => AUTO_EXPOSURE_ADAPT_COMP,
        bloom_prefilter => BLOOM_PREFILTER_COMP,
        bloom_down => BLOOM_DOWN_COMP,
        bloom_up => BLOOM_UP_COMP,
        post_taa_aces => POST_TAA_ACES_COMP,
        post_tonemap => POST_TONEMAP_COMP,
    }
    rays {
        wc_place_rt => WC_PLACE_RT_COMP,
        wc_direct_rt => WC_DIRECT_RT_COMP,
        rc_trace => RC_TRACE_COMP,
        mega_visibility_rt => MEGA_VISIBILITY_RT_COMP,
        lighting_rt => LIGHTING_RT_COMP,
        fog_rt => FOG_RT_COMP,
        ray_shadow => RAY_SHADOW_COMP,
        gi_rt => GI_RT_COMP,
        ray_skin => RAY_SKIN_COMP,
        reflections_rt => REFLECTIONS_RT_COMP,
        resampled_reflections_rt => RESTIR_REFLECTIONS_RT_COMP,
        transmission_rt => TRANSMISSION_RT_COMP,
    }
    materials [
        MATERIAL_RESOLVE_PBR_COMP,
        MATERIAL_RESOLVE_TOON_COMP,
        MATERIAL_RESOLVE_FOLIAGE_COMP,
        MATERIAL_RESOLVE_WATER_COMP,
        MATERIAL_RESOLVE_EMITTER_COMP,
        MATERIAL_RESOLVE_TERRAIN_COMP,
    ]
    filters [
        TEMPORAL_SHADOW_COMP,
        TEMPORAL_DIRECT_COMP,
        TEMPORAL_SPECULAR_COMP,
    ]
}

struct RasterPipelines {
    geometry_vis: vk::Pipeline,
    shadow_depth: vk::Pipeline,
    cluster_mesh: vk::Pipeline,
    brick_mesh: vk::Pipeline,
    cluster_shadow_mesh: vk::Pipeline,
    brick_shadow_mesh: vk::Pipeline,
    vsm_raster: vk::Pipeline,
    vsm_tri: vk::Pipeline,
    vsm_brick: vk::Pipeline,
}

fn raster_pipelines(
    device: Arc<VulkanDevice>,
    bindless: &BindlessHeap,
) -> Result<(PipelinePool, RasterPipelines)> {
    let mesh = device.supports_mesh_shader;
    let depth = vk::Format::D32_SFLOAT;
    let atlas = vk::Format::UNDEFINED;
    let mut pool = PipelinePool::new(device, bindless.pipeline_layout);
    let [
        cluster_mesh,
        brick_mesh,
        cluster_shadow_mesh,
        brick_shadow_mesh,
        vsm_tri,
        vsm_brick,
    ] = if mesh {
        [
            pool.raster(
                Mesh(shaders::CLUSTER_MESH_MESH),
                Some(shaders::VIS_TRI_FRAG),
                depth,
            )?,
            pool.raster(
                Mesh(shaders::BRICK_MESH_MESH),
                Some(shaders::BRICK_FRAG_FRAG),
                depth,
            )?,
            pool.raster(
                Mesh(shaders::CLUSTER_SHADOW_MESH),
                Some(shaders::FAR_COVERAGE_FRAG),
                depth,
            )?,
            pool.raster(
                Mesh(shaders::BRICK_SHADOW_MESH),
                Some(shaders::BRICK_SHADOW_FRAG),
                depth,
            )?,
            pool.raster(
                Mesh(shaders::CLUSTER_SHADOW_MESH),
                Some(shaders::VSM_RASTER_FRAG),
                atlas,
            )?,
            pool.raster(
                Mesh(shaders::BRICK_SHADOW_MESH),
                Some(shaders::VSM_BRICK_FRAG),
                atlas,
            )?,
        ]
    } else {
        [vk::Pipeline::null(); 6]
    };
    let raster = RasterPipelines {
        geometry_vis: pool.raster(
            Vertex(shaders::GEOMETRY_VIS_VERT),
            Some(shaders::GEOMETRY_VIS_FRAG),
            depth,
        )?,
        shadow_depth: pool.raster(
            Vertex(shaders::SHADOW_DEPTH_VERT),
            Some(shaders::FAR_COVERAGE_FRAG),
            depth,
        )?,
        cluster_mesh,
        brick_mesh,
        cluster_shadow_mesh,
        brick_shadow_mesh,
        vsm_raster: pool.raster(
            Vertex(shaders::SHADOW_DEPTH_VERT),
            Some(shaders::VSM_RASTER_FRAG),
            atlas,
        )?,
        vsm_tri,
        vsm_brick,
    };
    Ok((pool, raster))
}
