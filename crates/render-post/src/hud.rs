//! Display-space HUD. One workgroup owns each touched tile, including overlap.
use crate::pipelines;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_hud::{HudBatch, HudFrame};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, MemoryClass, MemoryLocation, RdgBufferUsage, RdgImageAccess,
    RdgQueue, RdgUsage, RenderBlackboard, RenderBuffer, RenderContext,
};
use engine_rhi::BufferUsage;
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
    let mut uploads = uploads.lock().expect("HUD upload lock poisoned");
    let HudUploads { batch, slots } = &mut *uploads;
    batch.prepare(frame, extent);
    let tile_count = batch.tiles.len() as u32;
    if tile_count == 0 {
        return Ok(());
    }

    // The render host waits for this flight slot before recording. Its previous
    // mapped buffer may now be overwritten or grown without touching other slots.
    let slot = env.frame_slot();
    if slots.len() <= slot {
        slots.resize_with(slot + 1, || None);
    }
    let primitives = bytemuck::cast_slice(frame.primitives());
    let tiles = bytemuck::cast_slice(&batch.tiles);
    let indices = bytemuck::cast_slice(&batch.indices);
    let tile_offset = primitives.len();
    let index_offset = tile_offset + tiles.len();
    let bytes = (index_offset + indices.len()) as u64;
    let buffer = &mut slots[slot];
    if buffer.as_ref().is_none_or(|old| old.size < bytes) {
        *buffer = Some(env.gpu_scene.create_buffer(
            MemoryClass::Upload,
            "HudDisplayList",
            bytes.next_power_of_two().max(4096),
            BufferUsage::STORAGE_BUFFER | BufferUsage::SHADER_DEVICE_ADDRESS,
            MemoryLocation::CpuToGpu,
        )?);
    }
    let buffer = buffer.as_mut().expect("HUD buffer allocated above");
    buffer.write_mapped(0, primitives)?;
    buffer.write_mapped(tile_offset, tiles)?;
    buffer.write_mapped(index_offset, indices)?;
    let pc = HudPush {
        primitives: buffer.device_address,
        tiles: buffer.device_address + tile_offset as u64,
        indices: buffer.device_address + index_offset as u64,
        ldr_slot: rdg.image_info(bb.ldr_output).storage_slot,
        width: extent[0],
        height: extent[1],
        tile_count,
    };
    let id = rdg.track_buffer(buffer.handle);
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
            engine_render_core::dispatch::dispatch_groups(tile_count),
        ),
        false,
    );
    Ok(())
}
