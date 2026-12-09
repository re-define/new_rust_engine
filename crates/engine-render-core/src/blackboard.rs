use crate::rdg::RdgImageId;
use std::any::{Any, TypeId};
use std::collections::HashMap;

/// Physical backing info registered into RDG for an imported/transient image resource.
#[derive(Clone, Copy, Debug)]
pub struct RenderImageResource {
    pub image: ash::vk::Image,
    pub view: ash::vk::ImageView,
    pub format: ash::vk::Format,
    pub aspect: ash::vk::ImageAspectFlags,
    pub extent: ash::vk::Extent3D,
    pub sampled_slot: u32,
    pub storage_slot: u32,
}

/// Strongly-typed named blackboard enabling completely decoupled communication between
/// `render-geometry`, `render-material`, `render-shadow`, `render-lighting`, `render-denoise`,
/// `render-effects`, and `render-post`.
#[derive(Default)]
pub struct RenderBlackboard {
    pub visibility_buffer: Option<RdgImageId>,
    pub gbuf_albedo: Option<RdgImageId>,
    pub gbuf_normal: Option<RdgImageId>,
    pub gbuf_pos: Option<RdgImageId>,
    pub depth_reverse_z: Option<RdgImageId>,
    pub motion_vectors: Option<RdgImageId>,
    pub shadow_map: Option<RdgImageId>,
    pub shadow_map_far: Option<RdgImageId>,
    pub vsm_pool: Option<RdgImageId>,
    pub shadow_mask: Option<RdgImageId>,
    pub raw_direct: Option<RdgImageId>,
    pub raw_indirect: Option<RdgImageId>,
    pub resolved_lighting: Option<RdgImageId>,
    pub hdr_color: Option<RdgImageId>,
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
