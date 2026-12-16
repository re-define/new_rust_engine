//! Typed data exchanged through the render blackboard. Only shared signal
//! contracts belong here. Producer-private resources stay in their feature.
use crate::{GpuSystemGraph, RdgBufferId, RdgBufferUsage};

#[derive(Clone, Copy)]
pub struct ComputeBuffer {
    pub id: RdgBufferId,
    pub address: u64,
    pub fresh: bool,
}
/// Camera-relative local light lists and global prefix, in layout::LIGHT_GRID
/// order. The producer owns the choice of broad phase and any scratch space.
#[derive(Clone, Copy)]
pub struct CameraLightGrid {
    pub id: RdgBufferId,
    pub address: u64,
}

/// Scene-linear reflected diffuse light plus emission (RGB9E5 per pixel).
/// Never contains camera-facing highlights, ambient or indirect light. Only
/// published when a secondary lighting consumer requests screen hit shading.
#[derive(Clone, Copy)]
pub struct DiffuseExitance(pub ComputeBuffer);

impl crate::RenderBlackboard {
    pub fn read_light_grid(
        &self,
        buffers: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> anyhow::Result<u64> {
        let grid = self.get_custom::<CameraLightGrid>().ok_or_else(|| {
            anyhow::anyhow!("light grid provider must publish the requested camera grid")
        })?;
        buffers.push((grid.id, RdgBufferUsage::ComputeStorageRead));
        Ok(grid.address)
    }

    pub fn read_exitance(
        &self,
        buffers: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> anyhow::Result<u64> {
        let signal = self.get_custom::<DiffuseExitance>().ok_or_else(|| {
            anyhow::anyhow!("lighting provider must publish the requested diffuse exitance")
        })?;
        buffers.push((signal.0.id, RdgBufferUsage::ComputeStorageRead));
        Ok(signal.0.address)
    }

    /// Shared by primary and secondary surface loaders.
    pub fn gbuffer_slots(&self, graph: &GpuSystemGraph) -> u32 {
        let albedo = graph.image_info(self.gbuf_albedo).sampled_slot;
        let normal = graph.image_info(self.gbuf_normal).sampled_slot;
        debug_assert!(albedo <= 0xffff && normal <= 0xffff);
        albedo | (normal << 16)
    }
}

/// RGB9E5 environment specular at the receiver. Kept out of the diffuse filter.
#[derive(Clone, Copy)]
pub struct SkySpecular(pub ComputeBuffer);

#[derive(Clone, Copy)]
pub struct FilteredShadow(pub ComputeBuffer);
#[derive(Clone, Copy)]
pub struct StochasticDirect {
    pub samples: ComputeBuffer,
    /// Pixel spacing of independent proposals. Set by the producer so a
    /// replacement lighting system can use the same filter.
    pub sample_stride: u32,
    /// Optional screen observations for history validation.
    pub visibility: Option<PixelHistory>,
}
/// Optional per-pixel diffuse guide, packed as two half floats.
/// X is the effective first-hit distance in meters (65504 for none).
/// Y is an occlusion-change response in [0, 1], independent of vendor.
#[derive(Clone, Copy)]
pub struct DiffuseSignal(pub ComputeBuffer);

#[derive(Clone, Copy)]
pub struct SpecularSignal {
    pub samples: ComputeBuffer,
    /// Raw trace uses uint2. Reconstructed samples add a uint2 surface guide.
    pub temporal: bool,
    /// Optional 32-byte paths including each measured ray direction. The
    /// temporal pass can verify endpoints when rays differ from a mirror.
    pub paths: Option<PixelHistory>,
}

#[derive(Clone, Copy)]
pub struct PixelHistory {
    pub previous: Option<ComputeBuffer>,
    pub current: ComputeBuffer,
}
impl PixelHistory {
    pub fn previous_address(&self) -> u64 {
        self.previous.map_or(0, |p| p.address)
    }
    /// Read an already produced pair in a later pass, without republishing it.
    pub fn read_pair(self, buffers: &mut Vec<(RdgBufferId, RdgBufferUsage)>) -> [u64; 2] {
        if let Some(previous) = self.previous {
            buffers.push((previous.id, RdgBufferUsage::ComputeStorageRead));
        }
        buffers.push((self.current.id, RdgBufferUsage::ComputeStorageRead));
        [self.previous_address(), self.current.address]
    }
    pub fn declare(
        &self,
        rdg: &mut GpuSystemGraph,
        buffers: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) {
        use crate::RdgBufferUsage as Access;
        if let Some(previous) = self.previous {
            buffers.push((previous.id, Access::ComputeStorageRead));
        }
        buffers.push((self.current.id, Access::ComputeStorageWrite));
        rdg.mark_external_buffer_output(self.current.id);
    }
}

/// The first 32 bytes of each 48-byte record are position/tag and
/// normal/depth. Nonpositive depth marks an empty slot. No queue offsets,
/// history layout or filtering decisions are exposed to cache providers.
#[derive(Clone, Copy)]
pub struct ScreenProbeSeeds {
    pub samples: ComputeBuffer,
    pub count: u32,
}

/// Read-only handle published after the world-space light update.
/// The directory, geometry and lighting records share one GPU allocation.
#[derive(Clone, Copy)]
pub struct LightingCacheFrame {
    pub cache: ComputeBuffer,
}

/// Available only when directional probes have finished updating.
#[derive(Clone, Copy)]
pub struct DirectionalCache(pub ComputeBuffer);

impl ComputeBuffer {
    pub fn clear(&self, rdg: &mut GpuSystemGraph, pass: &'static str) {
        rdg.fill_buffer(pass, self.id, 0);
    }
}
