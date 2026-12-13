//! Shader selection and capability gates for the default render systems.
use crate::shaders;
use anyhow::Result;
use ash::vk;
use engine_rhi_vulkan::{
    BindlessHeap, VulkanDevice,
    pipelines::{
        PipelinePool,
        RasterSource::{Mesh, Vertex},
    },
};
use std::sync::Arc;

pub struct RenderPipelines {
    _pool: PipelinePool,
    pub gpu_scene_scatter: vk::Pipeline,
    pub cull_frustum: vk::Pipeline,
    pub hiz_build: vk::Pipeline,
    pub geometry_vis: vk::Pipeline,
    pub shadow_depth: vk::Pipeline,
    pub cluster_instances: vk::Pipeline,
    pub cluster_bvh: vk::Pipeline,
    pub cluster_occlusion: vk::Pipeline,
    pub cluster_mesh: vk::Pipeline,
    pub cluster_soft_rast: vk::Pipeline,
    pub brick_mesh: vk::Pipeline,
    pub brick_depth_prefix: vk::Pipeline,
    pub brick_depth_scatter: vk::Pipeline,
    pub brick_soft_rast: vk::Pipeline,
    pub cluster_shadow_mesh: vk::Pipeline,
    pub brick_shadow_mesh: vk::Pipeline,
    pub material_bin_count: vk::Pipeline,
    pub material_bin_reserve: vk::Pipeline,
    pub material_bin_scatter: vk::Pipeline,
    pub material_resolve_bins: [vk::Pipeline; 6],
    pub vsm_check: vk::Pipeline,
    pub vsm_cull: vk::Pipeline,
    pub vsm_clear: vk::Pipeline,
    pub vsm_raster: vk::Pipeline,
    pub vsm_tri: vk::Pipeline,
    pub vsm_brick: vk::Pipeline,
    pub vsm_invalidate: vk::Pipeline,
    pub vsm_mark: vk::Pipeline,
    pub vsm_allocate: vk::Pipeline,
    pub vsm_populate: vk::Pipeline,
    pub shadow_mask: vk::Pipeline,
    pub sky_transmittance: vk::Pipeline,
    pub sky_multiscatter: vk::Pipeline,
    pub sky_view: vk::Pipeline,
    pub sky_aerial: vk::Pipeline,
    pub sky_ibl_sh: vk::Pipeline,
    pub sky_ibl_prefilter: vk::Pipeline,
    pub gtao: vk::Pipeline,
    pub gtao_blur: vk::Pipeline,
    pub light_grid_cull: vk::Pipeline,
    pub lighting_rt: vk::Pipeline,
    pub fog_rt: vk::Pipeline,
    pub ray_shadow: vk::Pipeline,
    pub gi_trace: vk::Pipeline,
    pub gi_filter: vk::Pipeline,
    pub gi_resolve: vk::Pipeline,
    pub gi_rt: vk::Pipeline,
    pub pcg_points: vk::Pipeline,
    pub particle_splat: vk::Pipeline,
    pub particle_resolve: vk::Pipeline,
    pub ray_skin: vk::Pipeline,
    pub lighting_direct: vk::Pipeline,
    pub denoise_atrous: vk::Pipeline,
    pub vol_fog_inject: vk::Pipeline,
    pub vol_fog_integrate: vk::Pipeline,
    pub sky_effects: vk::Pipeline,
    pub auto_exposure_hist: vk::Pipeline,
    pub auto_exposure_adapt: vk::Pipeline,
    pub bloom_prefilter: vk::Pipeline,
    pub bloom_down: vk::Pipeline,
    pub bloom_up: vk::Pipeline,
    pub post_taa_aces: vk::Pipeline,
    pub post_tonemap: vk::Pipeline,
}

impl RenderPipelines {
    pub fn new(device: Arc<VulkanDevice>, bindless: &BindlessHeap) -> Result<Self> {
        let mesh = device.supports_mesh_shader;
        let ray = device.mega.is_some();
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
                pool.raster(Mesh(shaders::CLUSTER_SHADOW_MESH), None, depth)?,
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
        let [lighting_rt, fog_rt, ray_shadow, gi_rt, ray_skin] = if ray {
            [
                pool.compute(shaders::LIGHTING_RT_COMP)?,
                pool.compute(shaders::FOG_RT_COMP)?,
                pool.compute(shaders::RAY_SHADOW_COMP)?,
                pool.compute(shaders::GI_RT_COMP)?,
                pool.compute(shaders::RAY_SKIN_COMP)?,
            ]
        } else {
            [vk::Pipeline::null(); 5]
        };
        Ok(Self {
            gpu_scene_scatter: pool.compute(shaders::GPU_SCENE_SCATTER_COMP)?,
            cull_frustum: pool.compute(shaders::CULL_FRUSTUM_COMP)?,
            hiz_build: pool.compute(shaders::HIZ_BUILD_COMP)?,
            geometry_vis: pool.raster(
                Vertex(shaders::GEOMETRY_VIS_VERT),
                Some(shaders::GEOMETRY_VIS_FRAG),
                depth,
            )?,
            shadow_depth: pool.raster(Vertex(shaders::SHADOW_DEPTH_VERT), None, depth)?,
            cluster_instances: pool.compute(shaders::CLUSTER_INSTANCES_COMP)?,
            cluster_bvh: pool.compute(shaders::CLUSTER_BVH_COMP)?,
            cluster_occlusion: pool.compute(shaders::CLUSTER_OCCLUSION_COMP)?,
            cluster_mesh,
            cluster_soft_rast: pool.compute(shaders::CLUSTER_SOFT_RAST_COMP)?,
            brick_mesh,
            brick_depth_prefix: pool.compute(shaders::BRICK_DEPTH_PREFIX_COMP)?,
            brick_depth_scatter: pool.compute(shaders::BRICK_DEPTH_SCATTER_COMP)?,
            brick_soft_rast: pool.compute(shaders::BRICK_SOFT_RAST_COMP)?,
            cluster_shadow_mesh,
            brick_shadow_mesh,
            material_bin_count: pool.compute(shaders::MATERIAL_BIN_COUNT_COMP)?,
            material_bin_reserve: pool.compute(shaders::MATERIAL_BIN_RESERVE_COMP)?,
            material_bin_scatter: pool.compute(shaders::MATERIAL_BIN_SCATTER_COMP)?,
            material_resolve_bins: [
                pool.compute(shaders::MATERIAL_RESOLVE_PBR_COMP)?,
                pool.compute(shaders::MATERIAL_RESOLVE_TOON_COMP)?,
                pool.compute(shaders::MATERIAL_RESOLVE_FOLIAGE_COMP)?,
                pool.compute(shaders::MATERIAL_RESOLVE_WATER_COMP)?,
                pool.compute(shaders::MATERIAL_RESOLVE_EMITTER_COMP)?,
                pool.compute(shaders::MATERIAL_RESOLVE_TERRAIN_COMP)?,
            ],
            vsm_check: pool.compute(shaders::VSM_CHECK_COMP)?,
            vsm_cull: pool.compute(shaders::VSM_CULL_COMP)?,
            vsm_clear: pool.compute(shaders::VSM_CLEAR_COMP)?,
            vsm_raster: pool.raster(
                Vertex(shaders::SHADOW_DEPTH_VERT),
                Some(shaders::VSM_RASTER_FRAG),
                atlas,
            )?,
            vsm_tri,
            vsm_brick,
            vsm_invalidate: pool.compute(shaders::VSM_INVALIDATE_COMP)?,
            vsm_mark: pool.compute(shaders::VSM_MARK_COMP)?,
            vsm_allocate: pool.compute(shaders::VSM_ALLOCATE_COMP)?,
            vsm_populate: pool.compute(shaders::VSM_POPULATE_COMP)?,
            shadow_mask: pool.compute(shaders::SHADOW_MASK_COMP)?,
            sky_transmittance: pool.compute(shaders::SKY_TRANSMITTANCE_COMP)?,
            sky_multiscatter: pool.compute(shaders::SKY_MULTISCATTER_COMP)?,
            sky_view: pool.compute(shaders::SKY_VIEW_COMP)?,
            sky_aerial: pool.compute(shaders::SKY_AERIAL_COMP)?,
            sky_ibl_sh: pool.compute(shaders::SKY_IBL_SH_COMP)?,
            sky_ibl_prefilter: pool.compute(shaders::SKY_IBL_PREFILTER_COMP)?,
            gtao: pool.compute(shaders::GTAO_COMP)?,
            gtao_blur: pool.compute(shaders::GTAO_BLUR_COMP)?,
            light_grid_cull: pool.compute(shaders::LIGHT_GRID_CULL_COMP)?,
            lighting_rt,
            fog_rt,
            ray_shadow,
            gi_trace: pool.compute(shaders::GI_TRACE_COMP)?,
            gi_filter: pool.compute(shaders::GI_FILTER_COMP)?,
            gi_resolve: pool.compute(shaders::GI_RESOLVE_COMP)?,
            gi_rt,
            pcg_points: pool.compute(shaders::PCG_POINTS_COMP)?,
            particle_splat: pool.compute(shaders::PARTICLE_SPLAT_COMP)?,
            particle_resolve: pool.compute(shaders::PARTICLE_RESOLVE_COMP)?,
            ray_skin,
            lighting_direct: pool.compute(shaders::LIGHTING_DIRECT_COMP)?,
            denoise_atrous: pool.compute(shaders::DENOISE_ATROUS_COMP)?,
            vol_fog_inject: pool.compute(shaders::VOL_FOG_INJECT_COMP)?,
            vol_fog_integrate: pool.compute(shaders::VOL_FOG_INTEGRATE_COMP)?,
            sky_effects: pool.compute(shaders::SKY_EFFECTS_COMP)?,
            auto_exposure_hist: pool.compute(shaders::AUTO_EXPOSURE_HIST_COMP)?,
            auto_exposure_adapt: pool.compute(shaders::AUTO_EXPOSURE_ADAPT_COMP)?,
            bloom_prefilter: pool.compute(shaders::BLOOM_PREFILTER_COMP)?,
            bloom_down: pool.compute(shaders::BLOOM_DOWN_COMP)?,
            bloom_up: pool.compute(shaders::BLOOM_UP_COMP)?,
            post_taa_aces: pool.compute(shaders::POST_TAA_ACES_COMP)?,
            post_tonemap: pool.compute(shaders::POST_TONEMAP_COMP)?,
            _pool: pool,
        })
    }
}
