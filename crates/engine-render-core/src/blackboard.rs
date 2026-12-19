use crate::gpu_scene::BuiltInTransient;
use crate::rdg::RdgImageId;
use engine_rhi::{Extent3D, Format, ImageAspect, ImageHandle, ImageLayout, ImageViewHandle};
use std::any::{Any, TypeId};
use std::collections::HashMap;

pub const MAX_BLOOM_MIPS: usize = 6;

/// Physical backing info registered into RDG for an imported/transient image resource.
#[derive(Clone, Copy, Debug)]
pub struct RenderImageResource {
    pub image: ImageHandle,
    pub view: ImageViewHandle,
    pub format: Format,
    pub aspect: ImageAspect,
    pub extent: Extent3D,
    pub mip_levels: u32,
    pub sampled_slot: u32,
    pub storage_slot: u32,
}

/// Strongly-typed named blackboard enabling completely decoupled communication between
/// `render-geometry`, `render-material`, `render-shadow`, `render-lighting`, `render-denoise`,
/// `render-effects`, `render-post`, and custom plugins.
pub struct RenderBlackboard {
    pub gbuf_albedo: RdgImageId,
    pub gbuf_normal: RdgImageId,
    pub depth_reverse_z: RdgImageId,
    /// RGBA16F: unjittered UV delta (current minus previous), previous view depth
    /// (zero invalidates reprojection), and a surface signature (zero for sky).
    pub motion_vectors: RdgImageId,
    pub shadow_mask: RdgImageId,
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
    named_transients: HashMap<&'static str, RdgImageId>,
    custom: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl RenderBlackboard {
    pub(crate) fn register(
        t: &crate::FrameRenderTargets,
        frame_index: u64,
        rdg: &mut crate::GpuSystemGraph,
    ) -> Self {
        use crate::FrameRenderTargets;
        let s = &t.slots;
        let ping = (frame_index as usize) % 2;
        let pong = 1 - ping;

        let mut transient_ids = Vec::with_capacity(t.transient.items.len());
        let mut named_transients = HashMap::with_capacity(t.transient.items.len());
        for item in &t.transient.items {
            let id = rdg.register_aliased_image(
                item.as_rdg_resource(),
                ImageLayout::Undefined,
                item.region,
            );
            rdg.name_image(id, item.name);
            named_transients.insert(item.name, id);
            transient_ids.push(id);
        }
        let tr = |which: BuiltInTransient| transient_ids[which.index()];
        let (bloom_mip_slots_s, bloom_mip_slots_u) = t.bloom_slots();

        Self {
            gbuf_albedo: tr(BuiltInTransient::GBufAlbedo),
            gbuf_normal: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.gbuf_normal,
                    s.gbuf_normal_s,
                    s.gbuf_normal_u,
                ),
                ImageLayout::Undefined,
            ),
            depth_reverse_z: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(&t.depth, u32::MAX, u32::MAX),
                ImageLayout::Undefined,
            ),
            motion_vectors: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(&t.motion, s.motion_s, s.motion_u),
                ImageLayout::Undefined,
            ),
            shadow_mask: tr(BuiltInTransient::ShadowMask),
            gtao_raw: tr(BuiltInTransient::GtaoRaw),
            gtao_filtered: tr(BuiltInTransient::GtaoFiltered),
            raw_direct: tr(BuiltInTransient::RawDirect),
            raw_indirect: tr(BuiltInTransient::RawIndirect),
            resolved_lighting: tr(BuiltInTransient::ResolvedLighting),
            reflections: tr(BuiltInTransient::Reflections),
            vol_fog_raw: tr(BuiltInTransient::VolFogRaw),
            vol_fog_integrated: tr(BuiltInTransient::VolFogIntegrated),
            hdr_color: tr(BuiltInTransient::HdrColor),
            bloom_pyramid: tr(BuiltInTransient::BloomPyramid),
            bloom_mip_slots_s,
            bloom_mip_slots_u,
            taa_history_prev: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.taa_history[ping],
                    s.taa_s[ping],
                    s.taa_u[ping],
                ),
                ImageLayout::ShaderReadOnlyOptimal,
            ),
            taa_history_next: rdg.register_image(
                FrameRenderTargets::as_rdg_resource(
                    &t.taa_history[pong],
                    s.taa_s[pong],
                    s.taa_u[pong],
                ),
                ImageLayout::Undefined,
            ),
            ldr_output: tr(BuiltInTransient::LdrOutput),
            named_transients,
            custom: HashMap::new(),
        }
    }

    /// Look up any built-in or plugin-declared transient image registered on `RenderSystemGraph`.
    pub fn transient_image(&self, name: &str) -> Option<RdgImageId> {
        self.named_transients.get(name).copied()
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
