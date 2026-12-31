//! Renderer-facing contract for optional temporal image reconstruction (zero Vulkan deps).

use crate::CameraSnapshot;
use anyhow::{Result, ensure};
use engine_rdg::{GpuCommand, RenderImageResource};
pub use engine_rhi::NativeDeviceHandle;
use engine_rhi::{
    CommandBufferHandle, ExtensionRequest, ExternalDispatch, ExternalKernel, PipelineHandle,
    PushConstants,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum ReconstructionMode {
    /// The regular in-engine TAA pass (or a copy with TAA disabled).
    #[default]
    Native,
    /// A provider resolves an already denoised HDR signal.
    SuperResolution,
    /// A provider owns denoising and image reconstruction together.
    RayReconstruction,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum ReconstructionQuality {
    #[default]
    Native,
    Quality,
    Balanced,
    Performance,
    UltraPerformance,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct ReconstructionRequest {
    pub mode: ReconstructionMode,
    pub quality: ReconstructionQuality,
}

impl ReconstructionRequest {
    /// Providers can reject an invalid negotiated extent before allocating
    /// their native feature. The host rechecks it before publishing a session.
    pub fn validate_input_size(self, input: [u32; 2], output: [u32; 2]) -> Result<()> {
        ensure!(
            input.iter().zip(output).all(|(&n, m)| n >= 16 && n <= m),
            "invalid reconstruction size {input:?} -> {output:?}"
        );
        ensure!(
            self.quality != ReconstructionQuality::Native || input == output,
            "native resolve must preserve extent"
        );
        Ok(())
    }
}

/// All colors are linear. Guides are front-surface signals at the input
/// resolution, never post-tonemap display colors.
#[derive(Clone, Copy)]
pub struct RayGuides {
    pub diffuse: RenderImageResource,
    pub specular: RenderImageResource,
    pub normal_roughness: RenderImageResource,
    pub hit_distance: RenderImageResource,
    pub diffuse_distance: RenderImageResource,
    pub disocclusion: RenderImageResource,
}

#[derive(Clone, Copy)]
pub struct ReconstructionFrame {
    pub color: RenderImageResource,
    pub output: RenderImageResource,
    pub reverse_z: RenderImageResource,
    /// Current pixel to previous pixel, no jitter. Units are input pixels.
    pub motion: RenderImageResource,
    pub guides: Option<RayGuides>,
    /// Row-major matrices for row vectors. Projection excludes jitter.
    pub world_to_view: [f32; 16],
    pub view_to_clip: [f32; 16],
    /// Projected displacement of geometry, measured in input pixels (right, down).
    pub jitter_pixels: [f32; 2],
    pub delta_ms: f32,
    pub reset: bool,
}

pub const TAA_JITTER_PHASES: u32 = 8;

/// Created once per device and view, with no SDK dependency in core.
pub trait ReconstructionProvider: ExtensionRequest + Send + Sync {
    fn name(&self) -> &'static str;
    /// Length of a Halton cycle at the negotiated input size. Return zero
    /// for a spatial provider. The caller can still request a fixed projection.
    fn jitter_phases(&self) -> u32 {
        TAA_JITTER_PHASES
    }
    fn initialize(&mut self, device: NativeDeviceHandle, output: [u32; 2]) -> Result<[u32; 2]>;
    /// # Safety
    /// Caller must own the recording primary buffer and provide graph-declared
    /// sampled inputs and a storage output on the initialized device.
    unsafe fn record(&self, cmd: CommandBufferHandle, frame: &ReconstructionFrame) -> Result<()>;
}
pub type ReconstructionFactory =
    fn(ReconstructionRequest) -> Result<Box<dyn ReconstructionProvider>>;

#[derive(Clone)]
pub struct Reconstruction {
    pub input: [u32; 2],
    pub output: [u32; 2],
    pub request: ReconstructionRequest,
    active: Option<Arc<Active>>,
}
struct Active {
    provider: Box<dyn ReconstructionProvider>,
    completed: AtomicU64,
    failed: AtomicBool,
}

impl Reconstruction {
    pub fn native(output: [u32; 2]) -> Self {
        Self {
            input: output,
            output,
            request: ReconstructionRequest::default(),
            active: None,
        }
    }
    pub fn initialize(
        mut provider: Box<dyn ReconstructionProvider>,
        device: NativeDeviceHandle,
        request: ReconstructionRequest,
        output: [u32; 2],
    ) -> Result<Self> {
        let input = provider.initialize(device, output)?;
        request.validate_input_size(input, output)?;
        let active = Some(Arc::new(Active {
            provider,
            completed: AtomicU64::new(0),
            failed: AtomicBool::new(false),
        }));
        Ok(Self {
            input,
            output,
            request,
            active,
        })
    }
    pub fn name(&self) -> Option<&'static str> {
        self.active.as_ref().map(|v| v.provider.name())
    }
    /// Update output/input extents when running native TAA reconstruction.
    /// External providers (e.g. DLSS) hold fixed SDK sessions and return `false`.
    pub fn resize_native(&mut self, output: [u32; 2]) -> bool {
        if self.active.is_some() {
            return false;
        }
        let clamped = [output[0].max(16), output[1].max(16)];
        self.input = clamped;
        self.output = clamped;
        true
    }
    pub fn jitter_phases(&self) -> u32 {
        match self.active.as_ref() {
            Some(active) if !active.failed.load(Ordering::Acquire) => {
                active.provider.jitter_phases()
            }
            _ if self.input != self.output => 0,
            _ => TAA_JITTER_PHASES,
        }
    }
    /// Apply only to the extracted view. World streaming and gameplay see
    /// the camera at the display resolution and keep their original clock.
    pub fn prepare_camera(&self, camera: &mut CameraSnapshot, frame: u64) {
        if self.active.is_none() {
            return;
        }
        [camera.width, camera.height] = self.input;
        if camera.jitter_ndc != [0.; 2] {
            camera.jitter_ndc = jitter(frame, self.input, self.jitter_phases());
        }
    }
    pub fn gradient_scale(&self) -> [f32; 2] {
        std::array::from_fn(|i| self.input[i] as f32 / self.output[i].max(1) as f32)
    }
    pub fn evaluations(&self) -> u64 {
        self.active
            .as_ref()
            .map_or(0, |v| v.completed.load(Ordering::Acquire))
    }
    pub fn failed(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|v| v.failed.load(Ordering::Acquire))
    }
    pub fn effective_request(&self) -> ReconstructionRequest {
        if self.failed() {
            ReconstructionRequest::default()
        } else {
            self.request
        }
    }
    /// Build a validated provider dispatch together with the native fallback.
    /// The post-processing system only supplies image resources and parameters.
    pub fn dispatch(
        &self,
        frame: ReconstructionFrame,
        fallback_pipeline: PipelineHandle,
        fallback_push: PushConstants,
        groups: [u32; 3],
    ) -> Result<(&'static str, GpuCommand)> {
        let Some(active) = self.active.clone() else {
            anyhow::bail!("no active reconstruction provider")
        };
        let rays = self.request.mode == ReconstructionMode::RayReconstruction;
        ensure!(
            rays == frame.guides.is_some(),
            "ray guide configuration mismatch"
        );
        let check_extent = |im: RenderImageResource, size: [u32; 2]| {
            ensure!(
                !im.image.is_null()
                    && !im.view.is_null()
                    && [im.extent.width, im.extent.height] == size
                    && im.mip_levels == 1,
                "invalid reconstruction image"
            );
            Ok::<_, anyhow::Error>(())
        };
        check_extent(frame.output, self.output)?;
        for im in [frame.color, frame.reverse_z, frame.motion] {
            check_extent(im, self.input)?;
        }
        if let Some(g) = frame.guides {
            for im in [
                g.diffuse,
                g.specular,
                g.normal_roughness,
                g.hit_distance,
                g.diffuse_distance,
                g.disocclusion,
            ] {
                check_extent(im, self.input)?;
            }
        }
        Ok((
            active.provider.name(),
            GpuCommand::External(ExternalDispatch {
                kernel: Box::new(Reconstruct { active, frame }),
                fallback_pipeline,
                fallback_push,
                groups,
            }),
        ))
    }
}

struct Reconstruct {
    active: Arc<Active>,
    frame: ReconstructionFrame,
}
impl ExternalKernel for Reconstruct {
    unsafe fn record(&self, cmd: CommandBufferHandle) -> Result<()> {
        ensure!(
            !self.active.failed.load(Ordering::Acquire),
            "reconstruction provider disabled"
        );
        // SAFETY: Resources, queue and layouts are supplied by the RHI graph.
        unsafe { self.active.provider.record(cmd, &self.frame) }.inspect_err(|_| {
            self.active.failed.store(true, Ordering::Release);
        })?;
        self.active.completed.fetch_add(1, Ordering::Release);
        Ok(())
    }
}

/// Sub-pixel sample position in the camera's reverse-Z projection. The
/// caller chooses the phase count independently from the display extent.
pub fn jitter(frame: u64, [w, h]: [u32; 2], phases: u32) -> [f32; 2] {
    fn halton(mut index: u32, base: u32) -> f32 {
        let (mut f, mut value) = (1., 0.);
        while index > 0 {
            f /= base as f32;
            value += f * (index % base) as f32;
            index /= base;
        }
        value
    }
    if phases == 0 {
        return [0.; 2];
    }
    let sample = (frame % u64::from(phases)) as u32 + 1;
    [
        (halton(sample, 2) - 0.5) * 2. / w.max(1) as f32,
        (halton(sample, 3) - 0.5) * 2. / h.max(1) as f32,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_dimensions_obey_each_axis_and_native_quality() -> Result<()> {
        let output = [1920, 1080];
        for mode in [
            ReconstructionMode::SuperResolution,
            ReconstructionMode::RayReconstruction,
        ] {
            let native = ReconstructionRequest {
                mode,
                quality: ReconstructionQuality::Native,
            };
            native.validate_input_size(output, output)?;
            assert!(native.validate_input_size([1920, 540], output).is_err());
            let scaled = ReconstructionRequest {
                quality: ReconstructionQuality::Balanced,
                ..native
            };
            scaled.validate_input_size([16, 16], output)?;
            scaled.validate_input_size([1280, 720], output)?;
            for bad in [[15, 540], [960, 15], [1921, 1080], [960, 1081]] {
                assert!(scaled.validate_input_size(bad, output).is_err(), "{bad:?}");
            }
        }
        Ok(())
    }
}
