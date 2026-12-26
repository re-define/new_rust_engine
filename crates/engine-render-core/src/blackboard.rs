//! Strongly-typed frame blackboard exchanging core spine targets and feature-owned
//! [`BlackboardSlot`] payloads across decoupled `render-*` systems with automatic
//! write-declaration verification.

use crate::gpu_scene::BuiltInTransient;
use crate::rdg::RdgImageId;
use anyhow::{Result, bail};
use engine_core::system_graph::GraphProduct;
pub use engine_rdg::RenderImageResource;
pub use engine_render_api::{
    BlackboardSlot, BloomSlot, BloomTargets, GtaoSlot, GtaoTargets, MAX_BLOOM_MIPS,
    ReflectionScratchSlot, ReflectionTarget, TaaHistorySlot, TaaHistoryTargets,
};
use engine_rhi::ImageLayout;
use std::any::{Any, TypeId};
use std::collections::HashMap;

/// Strongly-typed blackboard connecting `render-geometry`, `render-material`, `render-shadow`,
/// `render-lighting`, `render-denoise`, `render-effects`, `render-post`, and custom plugins.
///
/// Only the core pipeline spine images live as direct fields; feature-private targets
/// (`GtaoSlot`, `BloomSlot`, `TaaHistorySlot`, `ReflectionScratchSlot`, and plugin slots)
/// are accessed via compile-time typed [`BlackboardSlot`] entries.
pub struct RenderBlackboard {
    pub gbuf_albedo: RdgImageId,
    pub gbuf_normal: RdgImageId,
    pub depth_reverse_z: RdgImageId,
    /// RGBA16F: unjittered UV delta (current minus previous), previous view depth
    /// (zero invalidates reprojection), and a surface signature (zero for sky).
    pub motion_vectors: RdgImageId,
    pub shadow_mask: RdgImageId,
    pub raw_direct: RdgImageId,
    pub raw_indirect: RdgImageId,
    pub resolved_lighting: RdgImageId,
    pub hdr_color: RdgImageId,
    pub ldr_output: RdgImageId,
    /// Named transient images (all built-ins + custom `RenderSystemGraph::declare_transient_image` entries).
    named_transients: HashMap<&'static str, RdgImageId>,
    custom: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
    /// Typed [`BlackboardSlot`] writes (`(slot_product, allowed_writers)`) recorded during the active system.
    step_written_slots: Vec<(&'static str, &'static [&'static str])>,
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

        let taa_prev = rdg.register_image(
            FrameRenderTargets::as_rdg_resource(
                &t.taa_history[ping],
                s.taa_s[ping],
                s.taa_u[ping],
            ),
            ImageLayout::ShaderReadOnlyOptimal,
        );
        let taa_next = rdg.register_image(
            FrameRenderTargets::as_rdg_resource(
                &t.taa_history[pong],
                s.taa_s[pong],
                s.taa_u[pong],
            ),
            ImageLayout::Undefined,
        );

        let mut board = Self {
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
            raw_direct: tr(BuiltInTransient::RawDirect),
            raw_indirect: tr(BuiltInTransient::RawIndirect),
            resolved_lighting: tr(BuiltInTransient::ResolvedLighting),
            hdr_color: tr(BuiltInTransient::HdrColor),
            ldr_output: tr(BuiltInTransient::LdrOutput),
            named_transients,
            custom: HashMap::new(),
            step_written_slots: Vec::new(),
        };
        // Register feature-private targets through strongly-typed BlackboardSlots
        // (seeded before feature recording so `step_written_products` starts empty).
        board.seed_slot::<GtaoSlot>(GtaoTargets {
            raw: tr(BuiltInTransient::GtaoRaw),
            filtered: tr(BuiltInTransient::GtaoFiltered),
        });
        board.seed_slot::<BloomSlot>(BloomTargets {
            pyramid: tr(BuiltInTransient::BloomPyramid),
            mip_slots_s: bloom_mip_slots_s,
            mip_slots_u: bloom_mip_slots_u,
        });
        board.seed_slot::<TaaHistorySlot>(TaaHistoryTargets {
            prev: taa_prev,
            next: taa_next,
        });
        board.seed_slot::<ReflectionScratchSlot>(ReflectionTarget(tr(
            BuiltInTransient::Reflections,
        )));
        board
    }

    /// Look up any built-in or plugin-declared (`RenderSystemGraph::declare_transient_image`)
    /// transient image registered in this frame by its descriptor name.
    #[inline]
    pub fn transient_image(&self, name: &str) -> Option<RdgImageId> {
        self.named_transients.get(name).copied()
    }

    /// Look up a required transient image declared via `RenderSystemGraph::declare_transient_image`.
    #[inline]
    pub fn require_transient_image(&self, name: &str) -> Result<RdgImageId> {
        self.transient_image(name).ok_or_else(|| {
            anyhow::anyhow!("missing declared transient image `{name}` on RenderBlackboard")
        })
    }

    /// Pre-seed a typed slot during frame target binding (not attributed to a feature system).
    pub(crate) fn seed_slot<S: BlackboardSlot>(&mut self, val: S::Value) {
        self.custom.insert(TypeId::of::<S>(), Box::new(val));
    }

    /// Publish a strongly-typed blackboard slot and record its allowed `S::ALLOWED_WRITERS`
    /// for automatic write-declaration audit by `RenderSystemGraph`.
    pub fn insert_slot<S: BlackboardSlot>(&mut self, val: S::Value) {
        self.custom.insert(TypeId::of::<S>(), Box::new(val));
        let product = S::Product::NAME;
        if !self.step_written_slots.iter().any(|&(p, _)| p == product) {
            self.step_written_slots.push((product, S::ALLOWED_WRITERS));
        }
    }

    /// Borrow a typed blackboard slot if published.
    #[inline]
    pub fn slot<S: BlackboardSlot>(&self) -> Option<&S::Value> {
        self.custom
            .get(&TypeId::of::<S>())
            .and_then(|b| b.downcast_ref::<S::Value>())
    }

    /// Mutably borrow a typed blackboard slot if published.
    #[inline]
    pub fn slot_mut<S: BlackboardSlot>(&mut self) -> Option<&mut S::Value> {
        self.custom
            .get_mut(&TypeId::of::<S>())
            .and_then(|b| b.downcast_mut::<S::Value>())
    }

    /// Borrow a required typed blackboard slot, returning a descriptive error naming the
    /// logical `GraphProduct` and slot type when absent.
    #[inline]
    pub fn require_slot<S: BlackboardSlot>(&self) -> Result<&S::Value> {
        self.slot::<S>().ok_or_else(|| {
            anyhow::anyhow!(
                "missing typed blackboard slot `{}` ({})",
                S::Product::NAME,
                std::any::type_name::<S>()
            )
        })
    }

    /// Begin tracking typed slot writes for one `RenderSystem::record` invocation.
    pub(crate) fn begin_system_writes(&mut self) {
        self.step_written_slots.clear();
    }

    /// Verify that every typed [`BlackboardSlot`] written during `system_name` matches at least
    /// one product declared in its `SystemSpec::writes`.
    pub(crate) fn verify_system_writes(
        &mut self,
        system_name: &str,
        declared_writes: &[&str],
    ) -> Result<()> {
        for &(product, allowed) in &self.step_written_slots {
            if !allowed.iter().any(|w| declared_writes.contains(w)) {
                bail!(
                    "render system `{system_name}` published typed blackboard slot `{product}` \
                     (allowed writers: {allowed:?}) without declaring any of them in SystemSpec::writes ({declared_writes:?})"
                );
            }
        }
        self.step_written_slots.clear();
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::products::prod;

    fn dummy_board() -> RenderBlackboard {
        let mut rdg = crate::GpuSystemGraph::default();
        let make = |rdg: &mut crate::GpuSystemGraph, id: u64, name: &'static str| {
            let img = rdg.register_image(
                RenderImageResource {
                    image: engine_rhi::ImageHandle::from_raw(id),
                    view: engine_rhi::ImageViewHandle::from_raw(id),
                    format: engine_rhi::Format::R16G16B16A16Sfloat,
                    aspect: engine_rhi::ImageAspect::COLOR,
                    extent: engine_rhi::Extent3D {
                        width: 16,
                        height: 16,
                        depth: 1,
                    },
                    mip_levels: 1,
                    array_layers: 1,
                    sampled_slot: 0,
                    storage_slot: 0,
                },
                ImageLayout::Undefined,
            );
            rdg.name_image(img, name);
            img
        };
        let core = make(&mut rdg, 1, "core");
        let custom_img = make(&mut rdg, 2, "CustomCaustics");
        let mut named_transients = HashMap::new();
        named_transients.insert("CustomCaustics", custom_img);
        RenderBlackboard {
            gbuf_albedo: core,
            gbuf_normal: core,
            depth_reverse_z: core,
            motion_vectors: core,
            shadow_mask: core,
            raw_direct: core,
            raw_indirect: core,
            resolved_lighting: core,
            hdr_color: core,
            ldr_output: core,
            named_transients,
            custom: HashMap::new(),
            step_written_slots: Vec::new(),
        }
    }

    #[test]
    fn blackboard_enforces_declared_slot_writes_and_resolves_custom_transients() {
        let mut bb = dummy_board();
        assert!(bb.transient_image("CustomCaustics").is_some());
        assert!(bb.require_transient_image("CustomCaustics").is_ok());
        assert!(bb.require_transient_image("MissingImage").is_err());

        // Undeclared typed slot write must fail audit.
        bb.begin_system_writes();
        bb.insert_slot::<crate::FilteredShadow>(crate::FilteredShadow(crate::ComputeBuffer {
            id: crate::GpuSystemGraph::default().track_buffer(engine_rhi::BufferHandle::from_raw(1)),
            address: 0x1000,
            fresh: true,
        }));
        assert!(bb.verify_system_writes("SneakyPass", &[prod::Hdr::NAME]).is_err());

        // Declared write passes audit.
        bb.begin_system_writes();
        bb.insert_slot::<crate::FilteredShadow>(crate::FilteredShadow(crate::ComputeBuffer {
            id: crate::GpuSystemGraph::default().track_buffer(engine_rhi::BufferHandle::from_raw(1)),
            address: 0x1000,
            fresh: true,
        }));
        assert!(
            bb.verify_system_writes("TemporalShadow", &[prod::FilteredShadow::NAME])
                .is_ok()
        );
    }
}
