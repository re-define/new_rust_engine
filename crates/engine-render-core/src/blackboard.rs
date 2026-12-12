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
#[derive(Default)]
pub struct RenderBlackboard {
    pub gbuf_albedo: Option<RdgImageId>,
    pub gbuf_normal: Option<RdgImageId>,
    pub depth_reverse_z: Option<RdgImageId>,
    /// RGBA16F: unjittered UV delta (current minus previous), previous view depth
    /// (zero invalidates reprojection), and a surface signature (zero for sky).
    pub motion_vectors: Option<RdgImageId>,
    pub shadow_map_far: Option<RdgImageId>,
    pub vsm_pool: Option<RdgImageId>,
    pub shadow_mask: Option<RdgImageId>,
    /// Physical SkyAtmosphere 4-LUTs + Time-Sliced SkyLight Specular Prefilter
    pub sky_transmittance: Option<RdgImageId>,
    pub sky_multiscatter: Option<RdgImageId>,
    pub sky_view: Option<RdgImageId>,
    pub sky_aerial: Option<RdgImageId>,
    pub sky_prefilter: Option<RdgImageId>,
    /// Half-Res HZB Short-Range GTAO + Bent Normal
    pub gtao_raw: Option<RdgImageId>,
    pub gtao_filtered: Option<RdgImageId>,
    pub raw_direct: Option<RdgImageId>,
    pub raw_indirect: Option<RdgImageId>,
    pub resolved_lighting: Option<RdgImageId>,
    /// 160×90×64 Froxel Volumetric Fog Atlas (`1280×720`)
    pub vol_fog_raw: Option<RdgImageId>,
    pub vol_fog_integrated: Option<RdgImageId>,
    pub hdr_color: Option<RdgImageId>,
    /// Single 6-Mip Dual-Kawase HDR Bloom Pyramid tracked per-mip by RDG Subresource Tracker!
    pub bloom_pyramid: Option<RdgImageId>,
    pub bloom_mip_slots_s: [u32; MAX_BLOOM_MIPS],
    pub bloom_mip_slots_u: [u32; MAX_BLOOM_MIPS],
    pub taa_history_prev: Option<RdgImageId>,
    pub taa_history_next: Option<RdgImageId>,
    pub ldr_output: Option<RdgImageId>,
    custom: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl RenderBlackboard {
    pub fn insert_custom<T: Send + Sync + 'static>(&mut self, val: T) {
        self.custom.insert(TypeId::of::<T>(), Box::new(val));
    }

    pub fn get_custom<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.custom
            .get(&TypeId::of::<T>())
            .and_then(|b| b.downcast_ref::<T>())
    }
}
