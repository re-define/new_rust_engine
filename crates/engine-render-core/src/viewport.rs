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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CameraSnapshot, DemandSet, RenderConfig, config::RayDemand, history::Inputs};
    use engine_core::time::{EngineClock, FrameInput};
    use glam::{DVec3, Vec3};

    fn test_camera(pos: DVec3, target: DVec3) -> CameraSnapshot {
        CameraSnapshot {
            world_pos: pos,
            target,
            fov_y_rad: std::f32::consts::FRAC_PI_3,
            near: 0.1,
            aspect: 16.0 / 9.0,
            width: 1280,
            height: 720,
            hour_of_day: 12.0,
            sun_toward_sky: Vec3::Y,
            moon_toward_sky: Vec3::NEG_Y,
            wind_strength: 0.0,
            exposure_ev: 0.0,
            jitter_ndc: [0.0, 0.0],
        }
    }

    #[test]
    fn independent_viewport_histories_never_clobber_each_other() {
        let mut clock = EngineClock::default();
        let t0 = clock.advance(FrameInput::WARMUP);
        let t1 = clock.advance(FrameInput::WARMUP);
        let cfg = RenderConfig::default();
        let demands = DemandSet::new();
        let inputs = Inputs::new(&cfg, RayDemand::default(), &demands, 0, 1);

        let mut primary_hist = ViewHistory::default();
        let mut pip_hist = ViewHistory::default();

        let cam_primary = test_camera(DVec3::new(0.0, 2.0, 0.0), DVec3::new(0.0, 2.0, -10.0));
        let cam_pip = test_camera(
            DVec3::new(250.0, 40.0, -120.0),
            DVec3::new(250.0, 20.0, -100.0),
        );

        // Cold frame resets both histories independently.
        let p0 = primary_hist.advance(&cam_primary, t0, inputs);
        let s0 = pip_hist.advance(&cam_pip, t0, inputs);
        assert_ne!(
            p0.flags & crate::layout::draw_flags::CAMERA_FLAG_CAMERA_CUT,
            0
        );
        assert_ne!(
            s0.flags & crate::layout::draw_flags::CAMERA_FLAG_CAMERA_CUT,
            0
        );

        // Teleporting PiP camera resets only PiP history while Primary stays temporally valid!
        let mut cam_pip_jumped = cam_pip.clone();
        cam_pip_jumped.world_pos = DVec3::new(-500.0, 10.0, 800.0);
        let p1 = primary_hist.advance(&cam_primary, t1, inputs);
        let s1 = pip_hist.advance(&cam_pip_jumped, t1, inputs);
        assert_eq!(
            p1.flags & crate::layout::draw_flags::CAMERA_FLAG_CAMERA_CUT,
            0
        );
        assert_ne!(
            s1.flags & crate::layout::draw_flags::CAMERA_FLAG_CAMERA_CUT,
            0
        );
        assert!(ViewportId::PRIMARY.is_primary());
        assert!(!ViewportId::new(1).is_primary());
    }
}
