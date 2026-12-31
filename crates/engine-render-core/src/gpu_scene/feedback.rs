//! GPU->CPU feedback retirement, per-frame light buffers, and skinning palette staging.

use super::*;
use crate::paging::{FEEDBACK_BYTES, read_feedback};
use anyhow::Context;

fn readback<'a>(
    buf: &'a GpuBuffer,
    bytes: usize,
    name: &'static str,
    frame: u64,
) -> Result<&'a [u8]> {
    let mapped = buf
        .read_mapped()
        .with_context(|| format!("map {name} for frame {frame}"))?;
    mapped.get(..bytes).with_context(|| {
        format!(
            "{name} for frame {frame} requires {bytes} bytes, got {}",
            mapped.len()
        )
    })
}

impl InFlightSlotPool {
    /// The render thread already waited for the retired slot's timeline value.
    pub(crate) fn receive_feedback(&mut self, slot: usize) -> Result<Option<u64>> {
        let fb = &self.frame_bufs[slot];
        let Some(frame) = fb.feedback_frame_id else {
            self.last_gpu_feedback = GpuFeedbackPacket::default();
            self.last_cluster_args.fill(0);
            self.last_svt_requests.clear();
            self.last_geom_feedback_requests.clear();
            self.last_geom_page_used_bits.fill(0);
            self.svt_feedback_probe_failures = 0;
            self.geom_feedback_probe_failures = 0;
            return Ok(None);
        };
        // Validate every column first. A partial read cannot replace the last
        // complete observation or turn unobserved pages into eviction candidates.
        let packet = readback(
            &fb.feedback_readback_buf,
            size_of::<GpuFeedbackPacket>(),
            "GpuFeedback",
            frame,
        )?;
        let args = readback(
            &fb.cluster_args_readback_buf,
            size_of_val(&self.last_cluster_args),
            "ClusterArgs",
            frame,
        )?;
        let svt = readback(
            &fb.svt_feedback_readback_buf,
            FEEDBACK_BYTES,
            "SvtFeedback",
            frame,
        )?;
        let geometry = readback(
            &fb.geom_feedback_readback_buf,
            FEEDBACK_BYTES,
            "GeomFeedback",
            frame,
        )?;
        let used = readback(
            &fb.geom_page_used_bits_readback_buf,
            size_of_val(&self.last_geom_page_used_bits),
            "GeomPageUsedBits",
            frame,
        )?;
        self.last_gpu_feedback = bytemuck::pod_read_unaligned(packet);
        bytemuck::cast_slice_mut(&mut self.last_cluster_args).copy_from_slice(args);
        bytemuck::cast_slice_mut(&mut self.last_geom_page_used_bits).copy_from_slice(used);
        self.svt_feedback_probe_failures = read_feedback(svt, &mut self.last_svt_requests);
        self.geom_feedback_probe_failures =
            read_feedback(geometry, &mut self.last_geom_feedback_requests);
        Ok(Some(frame))
    }
}

impl GpuSceneCache {
    pub(crate) fn write_lights(&mut self, slot: usize, snapshot: &RenderSnapshot) -> Result<()> {
        let count = snapshot.scene.lights.len().min(Self::MAX_LIGHTS);
        self.world.active_light_count = count as u32;
        self.world.light_load = snapshot.scene.light_load;
        if !snapshot.scene.secondary_lights.is_empty() {
            self.slots.frame_bufs[slot]
                .world_lights
                .write_mapped(0, bytemuck::cast_slice(&snapshot.scene.secondary_lights))?;
        }
        if count > 0 {
            // The optional proposal column follows only the live prefix.
            // Keep the shared 64-byte GpuLight stride and secondary ABI.
            let buf = &mut self.slots.frame_bufs[slot].lights_buf;
            let lights = bytemuck::cast_slice(&snapshot.scene.lights[..count]);
            buf.write_mapped(0, lights)?;
            buf.write_mapped(
                lights.len(),
                bytemuck::cast_slice(&snapshot.scene.light_history[..count]),
            )?;
        }
        Ok(())
    }

    /// Borrow the palette column directly. Reserve it before optional streaming
    /// uploads. Falling back to a stale slot would mix poses from different frames.
    pub(crate) fn stage_skins(
        &mut self,
        slot: usize,
        snapshot: &RenderSnapshot,
        staging: &mut StagingRingBuffer,
        cur_tl: u64,
        copies: &mut Vec<StagingCopyCmd>,
    ) -> Result<()> {
        let matrices = &snapshot.scene.skin_matrices;
        if !matrices.is_empty() {
            let n = matrices.len().min(Self::MAX_SKIN_MATRICES);
            let bytes = bytemuck::cast_slice(&matrices[..n]);
            self.slots.frame_bufs[slot].ensure_skins_capacity(
                &self.shared.device,
                &self.shared.deletions,
                cur_tl,
                slot,
                bytes.len() as u64,
            )?;
            let alloc = staging
                .allocate_and_write(bytes, 64)?
                .ok_or_else(|| anyhow::anyhow!("staging ring exhausted for {n} skin matrices"))?;
            copies.push(StagingCopyCmd {
                src_buffer: alloc.buffer,
                src_offset: alloc.offset,
                dst_buffer: self.slots.frame_bufs[slot].skins_gpu_buf.handle,
                dst_offset: 0,
                size: alloc.size,
            });
            staging.mark_submitted(cur_tl);
        }
        Ok(())
    }
}
