//! Multi-viewport / multi-camera RDG parameterization (`ViewportId`, `RenderViewport`).
//!
//! Encapsulates all viewport-scoped GPU targets, temporal histories (`ViewHistory`),
//! light key histories (`KeyHistory`), viewport-isolated feature state (`FeatureStorage`),
//! and display reconstruction sessions (`Reconstruction`) so multiple independent cameras
//! (primary view, picture-in-picture, editor panels, portals, or reflection probes) execute
//! through the same `RenderSystemGraph` without clobbering each other's history or targets.

use crate::{
    FeatureStorage, TransientLifetimePlan,
    gpu_scene::{FrameRenderTargets, light_history::KeyHistory},
    history::ViewHistory,
    reconstruction::Reconstruction,
};
use anyhow::Result;
use engine_rhi_vulkan::{BindlessHeap, DeferredDeletionQueue, VulkanDevice};
use std::sync::Arc;

/// Stable identifier for an isolated rendering viewport inside `GpuSceneCache`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ViewportId(pub u32);

impl ViewportId {
    /// Default primary swapchain / benchmark viewport (`ViewportId(0)`).
    pub const PRIMARY: Self = Self(0);

    #[inline]
    pub const fn new(id: u32) -> Self {
        Self(id)
    }

    #[inline]
    pub const fn is_primary(self) -> bool {
        self.0 == 0
    }
}

/// Self-contained per-viewport GPU targets, temporal histories, reconstruction session,
/// and viewport-scoped `FeatureStorage` (e.g. per-camera auto-exposure adaptation).
pub struct RenderViewport {
    pub id: ViewportId,
    pub targets: FrameRenderTargets,
    pub(crate) view_history: ViewHistory,
    pub(crate) key_history: KeyHistory,
    pub reconstruction: Reconstruction,
    pub reset_reconstruction: bool,
    pub features: FeatureStorage,
}

impl RenderViewport {
    /// Construct a `RenderViewport` wrapping an already-created `Reconstruction` session
    /// (used for `ViewportId::PRIMARY` where external providers like DLSS may be attached).
    pub fn from_reconstruction(
        id: ViewportId,
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        reconstruction: Reconstruction,
        transient_plan: Option<&TransientLifetimePlan>,
    ) -> Result<Self> {
        let targets = FrameRenderTargets::new(
            Arc::clone(device),
            bindless,
            &reconstruction,
            transient_plan,
        )?;
        Ok(Self {
            id,
            targets,
            view_history: ViewHistory::default(),
            key_history: KeyHistory::default(),
            reconstruction,
            reset_reconstruction: true,
            features: FeatureStorage::default(),
        })
    }

    /// Allocate an independent secondary viewport with its own targets, temporal histories,
    /// and native reconstruction session at `extent`.
    pub fn new(
        id: ViewportId,
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        extent: [u32; 2],
        transient_plan: Option<&TransientLifetimePlan>,
    ) -> Result<Self> {
        let output = [extent[0].max(16), extent[1].max(16)];
        Self::from_reconstruction(
            id,
            device,
            bindless,
            Reconstruction::native(output),
            transient_plan,
        )
    }

    /// Retire all GPU images, bindless slots, and viewport-scoped feature resources onto the deferred deletion queue.
    pub fn retire(
        self,
        bindless: &BindlessHeap,
        retire_timeline: u64,
        deletions: &DeferredDeletionQueue,
    ) {
        self.features.retire_all(deletions, retire_timeline);
        self.targets.retire(bindless, deletions, retire_timeline);
    }
}
