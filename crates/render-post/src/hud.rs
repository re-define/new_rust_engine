//! Display-space HUD. One workgroup owns each touched tile, including overlap.
use crate::pipelines;
use anyhow::{Context, Result, ensure};
use bytemuck::{Pod, Zeroable};
use engine_hud::{HudBatch, HudFrame};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, MemoryClass, MemoryLocation, RdgBufferUsage, RdgImageAccess,
    RdgQueue, RdgUsage, RenderBlackboard, RenderBuffer, RenderContext,
};
use engine_rhi::{BufferHandle, BufferUsage};
use std::sync::Mutex;

include!(concat!(env!("OUT_DIR"), "/hud_struct_checks.rs"));

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct HudPush {
    primitives: u64,
    tiles: u64,
    indices: u64,
    ldr_slot: u32,
    width: u32,
    height: u32,
    tile_count: u32,
}
engine_render_core::assert_push_abi!(HudPush => pipelines::shaders::HUD_COMP_PUSH_BYTES);

#[derive(Default)]
struct HudUploads {
    batch: HudBatch,
    slots: Vec<Option<RenderBuffer>>,
}

impl HudUploads {
    fn prepare(
        &mut self,
        frame: &HudFrame,
        extent: [u32; 2],
        slot: usize,
        ldr_slot: u32,
        allocate: impl FnOnce(u64) -> Result<RenderBuffer>,
    ) -> Result<Option<(BufferHandle, HudPush)>> {
        self.batch
            .prepare(frame, extent)
            .context("binning HUD display list")?;
        if self.batch.tiles.is_empty() {
            return Ok(None);
        }
        let tile_count = u32::try_from(self.batch.tiles.len()).context("HUD tile count")?;
        let primitives = bytemuck::cast_slice(frame.primitives());
        let tiles = bytemuck::cast_slice(&self.batch.tiles);
        let indices = bytemuck::cast_slice(&self.batch.indices);
        let tile_offset = primitives.len();
        let index_offset = tile_offset
            .checked_add(tiles.len())
            .context("HUD index offset")?;
        let bytes = index_offset
            .checked_add(indices.len())
            .context("HUD upload size")? as u64;

        // The host retired only this flight slot. Publish a larger buffer only
        // after the complete display list has been written successfully.
        if self.slots.len() <= slot {
            self.slots.resize_with(slot + 1, || None);
        }
        let current = &mut self.slots[slot];
        let mut replacement = if current.as_ref().is_none_or(|old| old.size < bytes) {
            let size = bytes
                .checked_next_power_of_two()
                .context("HUD capacity")?
                .max(4096);
            Some(allocate(size).with_context(|| format!("allocating HUD slot {slot} ({size} B)"))?)
        } else {
            None
        };
        let buffer = replacement
            .as_mut()
            .or(current.as_mut())
            .context("missing HUD buffer")?;
        let base = buffer.device_address;
        ensure!(
            base != 0 && base.checked_add(bytes - 1).is_some() && buffer.size >= bytes,
            "invalid HUD slot {slot} address or capacity for {bytes} bytes"
        );
        buffer
            .write_mapped(0, primitives)
            .context("writing HUD primitives")?;
        buffer
            .write_mapped(tile_offset, tiles)
            .context("writing HUD tiles")?;
        buffer
            .write_mapped(index_offset, indices)
            .context("writing HUD indices")?;
        let handle = buffer.handle;
        if replacement.is_some() {
            *current = replacement;
        }
        Ok(Some((
            handle,
            HudPush {
                primitives: base,
                tiles: base + tile_offset as u64,
                indices: base + index_offset as u64,
                ldr_slot,
                width: extent[0],
                height: extent[1],
                tile_count,
            },
        )))
    }
}

pub(super) fn record(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &RenderBlackboard,
    pipes: &pipelines::PostPipelines,
    extent: [u32; 2],
) -> Result<()> {
    let Some(frame) = env
        .snapshot
        .extensions
        .get::<HudFrame>()
        .filter(|f| !f.is_empty())
    else {
        return Ok(());
    };
    let uploads = env
        .gpu_scene
        .viewport
        .features
        .get_or_init(|| Ok(Mutex::new(HudUploads::default())))?;
    let prepared = uploads
        .lock()
        .map_err(|_| anyhow::anyhow!("HUD upload lock poisoned"))?
        .prepare(
            frame,
            extent,
            env.frame_slot(),
            rdg.image_info(bb.ldr_output).storage_slot,
            |size| {
                env.gpu_scene.create_buffer(
                    MemoryClass::Upload,
                    "HudDisplayList",
                    size,
                    BufferUsage::STORAGE_BUFFER | BufferUsage::SHADER_DEVICE_ADDRESS,
                    MemoryLocation::CpuToGpu,
                )
            },
        )?;
    let Some((handle, pc)) = prepared else {
        return Ok(());
    };
    let id = rdg.track_buffer(handle);
    rdg.add_system(
        "HudComposite",
        RdgQueue::Graphics,
        vec![RdgImageAccess::all(
            bb.ldr_output,
            RdgUsage::ComputeStorageReadWrite,
        )],
        vec![(id, RdgBufferUsage::ComputeStorageRead)],
        GpuCommand::compute(
            pipes.hud,
            &pc,
            engine_render_core::dispatch::dispatch_groups(pc.tile_count),
        ),
        false,
    );
    Ok(())
}

#[cfg(test)]
mod tests;
