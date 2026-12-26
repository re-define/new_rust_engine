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
    /// Logical `GraphProduct::NAME` tokens published via `insert_slot::<S>` during the current system.
    step_written_products: Vec<&'static str>,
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
            step_written_products: Vec::new(),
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

    /// Publish a strongly-typed blackboard slot and record its logical `S::Product::NAME`
    /// for automatic write-declaration audit by `RenderSystemGraph`.
    pub fn insert_slot<S: BlackboardSlot>(&mut self, val: S::Value) {
        self.custom.insert(TypeId::of::<S>(), Box::new(val));
        let product = S::Product::NAME;
        if !self.step_written_products.contains(&product) {
            self.step_written_products.push(product);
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
        self.step_written_products.clear();
    }

    /// Verify that every typed [`BlackboardSlot`] written during `system_name` matches a
    /// product declared in its `SystemSpec::writes`.
    pub(crate) fn verify_system_writes(
        &mut self,
        system_name: &str,
        declared_writes: &[&str],
    ) -> Result<()> {
        for &product in &self.step_written_products {
            if !declared_writes.contains(&product) {
                bail!(
                    "render system `{system_name}` published typed blackboard slot `{product}` \
                     without declaring it in SystemSpec::writes ({declared_writes:?})"
                );
            }
        }
        self.step_written_products.clear();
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
