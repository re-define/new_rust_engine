use crate::rdg::RdgImageId;
use std::any::{Any, TypeId};
use std::collections::HashMap;

pub const MAX_BLOOM_MIPS: usize = 6;

/// Physical backing info registered into RDG for an imported/transient image resource.
#[derive(Clone, Copy, Debug)]
pub struct RenderImageResource {
    pub image: ash::vk::Image,
    pub view: ash::vk::ImageView,
    pub format: ash::vk::Format,
    pub aspect: ash::vk::ImageAspectFlags,
    pub extent: ash::vk::Extent3D,
    pub mip_levels: u32,
    pub sampled_slot: u32,
    pub storage_slot: u32,
}

/// Strongly-typed named blackboard enabling completely decoupled communication between
/// `render-geometry`, `render-material`, `render-shadow`, `render-lighting`, `render-denoise`,
/// `render-effects`, and `render-post`.
pub struct RenderBlackboard {
    pub gbuf_albedo: RdgImageId,
    pub gbuf_normal: RdgImageId,
    pub depth_reverse_z: RdgImageId,
    /// RGBA16F: unjittered UV delta (current minus previous), previous view depth
    /// (zero invalidates reprojection), and a surface signature (zero for sky).
    pub motion_vectors: RdgImageId,
    pub shadow_map_far: RdgImageId,
    pub vsm_pool: RdgImageId,
    pub shadow_mask: RdgImageId,
    /// Physical SkyAtmosphere 4-LUTs + Time-Sliced SkyLight Specular Prefilter
    pub sky_transmittance: RdgImageId,
    pub sky_multiscatter: RdgImageId,
    pub cloud_field: RdgImageId,
    pub sky_view: RdgImageId,
    pub sky_aerial: RdgImageId,
    pub sky_prefilter: RdgImageId,
    /// Half-Res HZB Short-Range GTAO + Bent Normal
    pub gtao_raw: RdgImageId,
    pub gtao_filtered: RdgImageId,
    pub raw_direct: RdgImageId,
    pub raw_indirect: RdgImageId,
    pub resolved_lighting: RdgImageId,
    pub reflections: RdgImageId,
    /// 160×90×64 Froxel Volumetric Fog Atlas (`1280×720`)
    pub vol_fog_raw: RdgImageId,
    pub vol_fog_integrated: RdgImageId,
    pub hdr_color: RdgImageId,
    /// Single 6-Mip Dual-Kawase HDR Bloom Pyramid tracked per-mip by RDG Subresource Tracker!
    pub bloom_pyramid: RdgImageId,
    pub bloom_mip_slots_s: [u32; MAX_BLOOM_MIPS],
    pub bloom_mip_slots_u: [u32; MAX_BLOOM_MIPS],
    pub taa_history_prev: RdgImageId,
    pub taa_history_next: RdgImageId,
    pub ldr_output: RdgImageId,
    custom: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl RenderBlackboard {
    pub(crate) fn register(
        t: &crate::FrameRenderTargets,
        frame_index: u64,
        rdg: &mut crate::GpuSystemGraph,
    ) -> Self {
        use crate::FrameRenderTargets;
        use ash::vk;
        let s = &t.slots;
        let ar = &t.alias_regions;
        let ping = (frame_index as usize) % 2;
        let pong = 1 - ping;

        Self {
            gbuf_albedo: rdg.register_aliased_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.gbuf_albedo,
                    s.gbuf_albedo_s,
                    s.gbuf_albedo_u,
                ),
                vk::ImageLayout::UNDEFINED,
                ar.gbuf_albedo,
            ),
            gbuf_normal: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.gbuf_normal,
                    s.gbuf_normal_s,
                    s.gbuf_normal_u,
                ),
                vk::ImageLayout::UNDEFINED,
            ),
            depth_reverse_z: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(&t.depth, u32::MAX, u32::MAX),
                vk::ImageLayout::UNDEFINED,
            ),
            motion_vectors: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(&t.motion, s.motion_s, s.motion_u),
                vk::ImageLayout::UNDEFINED,
            ),
            shadow_map_far: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.shadow_map_far,
                    s.shadow_map_far_s,
                    u32::MAX,
                ),
                vk::ImageLayout::UNDEFINED,
            ),
            vsm_pool: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(&t.vsm_pool, s.vsm_pool_s, s.vsm_pool_u),
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            ),
            shadow_mask: rdg.register_aliased_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.shadow_mask,
                    s.shadow_mask_s,
                    s.shadow_mask_u,
                ),
                vk::ImageLayout::UNDEFINED,
                ar.shadow_mask,
            ),
            sky_transmittance: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.sky_transmittance,
                    s.sky_transmittance_s,
                    s.sky_transmittance_u,
                ),
                vk::ImageLayout::UNDEFINED,
            ),
            sky_multiscatter: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.sky_multiscatter,
                    s.sky_multiscatter_s,
                    s.sky_multiscatter_u,
                ),
                vk::ImageLayout::UNDEFINED,
            ),
            cloud_field: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.cloud_field,
                    s.cloud_field_s,
                    s.cloud_field_u,
                ),
                vk::ImageLayout::UNDEFINED,
            ),
            sky_view: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(&t.sky_view, s.sky_view_s, s.sky_view_u),
                vk::ImageLayout::UNDEFINED,
            ),
            sky_aerial: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(&t.sky_aerial, s.sky_aerial_s, s.sky_aerial_u),
                vk::ImageLayout::UNDEFINED,
            ),
            sky_prefilter: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.sky_prefilter,
                    s.sky_prefilter_s,
                    s.sky_prefilter_u,
                ),
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            ),
            gtao_raw: rdg.register_aliased_image(
                FrameRenderTargets::as_rdg_resource(&t.gtao_raw, s.gtao_raw_s, s.gtao_raw_u),
                vk::ImageLayout::UNDEFINED,
                ar.gtao_raw,
            ),
            gtao_filtered: rdg.register_aliased_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.gtao_filtered,
                    s.gtao_filtered_s,
                    s.gtao_filtered_u,
                ),
                vk::ImageLayout::UNDEFINED,
                ar.gtao_filtered,
            ),
            raw_direct: rdg.register_aliased_image(
                FrameRenderTargets::as_rdg_resource(&t.raw_direct, s.raw_direct_s, s.raw_direct_u),
                vk::ImageLayout::UNDEFINED,
                ar.raw_direct,
            ),
            raw_indirect: rdg.register_aliased_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.raw_indirect,
                    s.raw_indirect_s,
                    s.raw_indirect_u,
                ),
                vk::ImageLayout::UNDEFINED,
                ar.raw_indirect,
            ),
            resolved_lighting: rdg.register_aliased_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.resolved_lighting,
                    s.resolved_s,
                    s.resolved_u,
                ),
                vk::ImageLayout::UNDEFINED,
                ar.resolved_lighting,
            ),
            reflections: rdg.register_aliased_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.reflections,
                    s.reflections_s,
                    s.reflections_u,
                ),
                vk::ImageLayout::UNDEFINED,
                ar.reflections,
            ),
            vol_fog_raw: rdg.register_aliased_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.vol_fog_raw,
                    s.vol_fog_raw_s,
                    s.vol_fog_raw_u,
                ),
                vk::ImageLayout::UNDEFINED,
                ar.vol_fog_raw,
            ),
            vol_fog_integrated: rdg.register_aliased_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.vol_fog_integrated,
                    s.vol_fog_integrated_s,
                    s.vol_fog_integrated_u,
                ),
                vk::ImageLayout::UNDEFINED,
                ar.vol_fog_integrated,
            ),
            hdr_color: rdg.register_aliased_image(
                FrameRenderTargets::as_rdg_resource(&t.hdr_color, s.hdr_s, s.hdr_u),
                vk::ImageLayout::UNDEFINED,
                ar.hdr_color,
            ),
            bloom_pyramid: rdg.register_aliased_image(
                FrameRenderTargets::as_rdg_resource(&t.bloom_pyramid, s.bloom_s[0], s.bloom_u[0]),
                vk::ImageLayout::UNDEFINED,
                ar.bloom_pyramid,
            ),
            bloom_mip_slots_s: s.bloom_s,
            bloom_mip_slots_u: s.bloom_u,
            taa_history_prev: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.taa_history[ping],
                    s.taa_s[ping],
                    s.taa_u[ping],
                ),
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            ),
            taa_history_next: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.taa_history[pong],
                    s.taa_s[pong],
                    s.taa_u[pong],
                ),
                vk::ImageLayout::UNDEFINED,
            ),
            ldr_output: rdg.register_aliased_image(
                FrameRenderTargets::as_rdg_resource(&t.ldr_output, s.ldr_s, s.ldr_u),
                vk::ImageLayout::UNDEFINED,
                ar.ldr_output,
            ),

            custom: HashMap::new(),
        }
    }

    pub fn insert_custom<T: Send + Sync + 'static>(&mut self, val: T) {
        self.custom.insert(TypeId::of::<T>(), Box::new(val));
    }

    pub fn get_or_insert_custom<T: Send + Sync + 'static>(
        &mut self,
        build: impl FnOnce() -> T,
    ) -> &T {
        self.custom
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Box::new(build()))
            .downcast_ref::<T>()
            .expect("blackboard type and key agree")
    }

    pub fn get_custom<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.custom
            .get(&TypeId::of::<T>())
            .and_then(|b| b.downcast_ref::<T>())
    }
}
