//! Mapped upload slots follow in-flight GPU frames. The particle history advances
//! only on frames with Niagara work, independently of the upload slot.

use anyhow::Result;
use bytemuck::Pod;
use engine_render_core::{MemoryClass, MemoryLocation, RenderBuffer, RenderContext};
use engine_rhi::{BufferHandle, BufferUsage};
use engine_vfx::{
    GPU_VFX_MAX_EMITTERS, GPU_VFX_MAX_RIBBON_QUADS, GPU_VFX_MAX_SPAWN_BATCHES, GpuVfxEmitterDesc,
    GpuVfxRibbonQuad, GpuVfxSpawnBatch, VfxFramePacket, VfxRibbonStyle,
};
use glam::DVec3;

pub(super) struct NiagaraUploads {
    emitters: [RenderBuffer; 2],
    spawns: [RenderBuffer; 2],
    ribbons: [RenderBuffer; 2],
    ribbon_scratch: Vec<GpuVfxRibbonQuad>,
    history: History,
}

pub(super) struct Upload {
    pub handle: BufferHandle,
    pub address: u64,
    pub count: u32,
}

pub(super) struct FrameUploads {
    pub emitters: Upload,
    pub spawns: Upload,
    pub ribbons: Upload,
    pub ribbon_add_count: u32,
    pub step: FrameStep,
}

#[derive(Default)]
struct History {
    camera: Option<DVec3>,
    alive_index: usize,
}

pub(super) struct FrameStep {
    pub reset: bool,
    pub camera_shift: [f32; 3],
    pub alive_index: usize,
}

impl History {
    fn advance(&mut self, camera: DVec3, reset_requested: bool) -> FrameStep {
        // Always store the camera, even if the first packet also requested a reset.
        let previous = self.camera.replace(camera);
        let alive_index = self.alive_index;
        self.alive_index ^= 1;
        FrameStep {
            reset: reset_requested || previous.is_none(),
            camera_shift: match previous {
                Some(prev) if !reset_requested => (prev - camera).as_vec3().to_array(),
                _ => [0.0; 3],
            },
            alive_index,
        }
    }
}

impl NiagaraUploads {
    pub(super) fn new(env: &RenderContext) -> Result<Self> {
        let pair = |base: &str, size: u64| -> Result<[RenderBuffer; 2]> {
            let create = |slot| {
                env.gpu_scene.create_buffer(
                    MemoryClass::Upload,
                    &format!("{base}_{slot}"),
                    size,
                    BufferUsage::STORAGE_BUFFER | BufferUsage::SHADER_DEVICE_ADDRESS,
                    MemoryLocation::CpuToGpu,
                )
            };
            Ok([create(0)?, create(1)?])
        };
        Ok(Self {
            emitters: pair(
                "NiagaraEmitters",
                u64::from(GPU_VFX_MAX_EMITTERS) * size_of::<GpuVfxEmitterDesc>() as u64,
            )?,
            spawns: pair(
                "NiagaraSpawns",
                u64::from(GPU_VFX_MAX_SPAWN_BATCHES) * size_of::<GpuVfxSpawnBatch>() as u64,
            )?,
            ribbons: pair(
                "NiagaraRibbons",
                u64::from(GPU_VFX_MAX_RIBBON_QUADS) * size_of::<GpuVfxRibbonQuad>() as u64,
            )?,
            ribbon_scratch: Vec::new(),
            history: History::default(),
        })
    }

    pub(super) fn prepare(
        &mut self,
        env: &RenderContext,
        vfx: &VfxFramePacket,
    ) -> Result<FrameUploads> {
        let slot = env.frame_slot();
        let (ribbons, ribbon_add_count) =
            group_ribbons(&vfx.ribbon_quads, &mut self.ribbon_scratch);
        Ok(FrameUploads {
            emitters: upload(&mut self.emitters[slot], &vfx.emitters)?,
            spawns: upload(&mut self.spawns[slot], &vfx.spawns)?,
            ribbons: upload(&mut self.ribbons[slot], ribbons)?,
            ribbon_add_count,
            step: self.history.advance(
                env.snapshot.camera.world_pos,
                vfx.reset_pool || env.snapshot.time.resets_history(),
            ),
        })
    }
}

fn upload<T: Pod>(buffer: &mut RenderBuffer, data: &[T]) -> Result<Upload> {
    if !data.is_empty() {
        buffer.write_mapped(0, bytemuck::cast_slice(data))?;
    }
    Ok(Upload {
        handle: buffer.handle,
        address: buffer.device_address,
        count: data.len() as u32,
    })
}

/// Preserve input order within each blend mode. Already grouped ribbons can be
/// uploaded directly without copying their 112-byte records into scratch.
fn group_ribbons<'a>(
    ribbons: &'a [GpuVfxRibbonQuad],
    scratch: &'a mut Vec<GpuVfxRibbonQuad>,
) -> (&'a [GpuVfxRibbonQuad], u32) {
    fn smoke(q: &GpuVfxRibbonQuad) -> bool {
        q.params[0].round() as u32 == VfxRibbonStyle::SmokeTrail as u32
    }
    let prefix = ribbons.iter().position(smoke).unwrap_or(ribbons.len());
    let tail = &ribbons[prefix..];
    if tail.iter().all(smoke) {
        return (ribbons, prefix as u32);
    }
    scratch.clear();
    scratch.reserve(ribbons.len());
    scratch.extend_from_slice(&ribbons[..prefix]);
    scratch.extend(tail.iter().filter(|q| !smoke(q)).copied());
    let add_count = scratch.len() as u32;
    scratch.extend(tail.iter().filter(|q| smoke(q)).copied());
    (scratch, add_count)
}

#[cfg(test)]
mod tests;
