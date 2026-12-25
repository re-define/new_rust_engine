//! GPU->CPU feedback retirement, per-frame light buffers, and skinning palette staging.

use super::*;

impl GpuSceneCache {
    /// The render thread already waited for the retired slot's timeline value.
    pub(crate) fn receive_feedback(&mut self, slot: usize) -> Result<()> {
        self.last_svt_requests.clear();
        if self.frame_bufs[slot].feedback_frame_id.is_some() {
            if let Ok(bytes) = self.frame_bufs[slot].feedback_readback_buf.read_mapped()
                && bytes.len() >= std::mem::size_of::<GpuFeedbackPacket>()
            {
                self.last_gpu_feedback = *bytemuck::from_bytes::<GpuFeedbackPacket>(
                    &bytes[..std::mem::size_of::<GpuFeedbackPacket>()],
                );
            }
            let args_bytes = std::mem::size_of_val(&self.last_cluster_args);
            if let Ok(cbytes) = self.frame_bufs[slot]
                .cluster_args_readback_buf
                .read_mapped()
                && cbytes.len() >= args_bytes
            {
                self.last_cluster_args
                    .copy_from_slice(bytemuck::cast_slice(&cbytes[..args_bytes]));
            }
            let fb = &self.frame_bufs[slot];
            self.svt_feedback_probe_failures = crate::paging::read_feedback(
                fb.svt_feedback_readback_buf.read_mapped()?,
                &mut self.last_svt_requests,
            );
            self.geom_feedback_probe_failures = crate::paging::read_feedback(
                fb.geom_feedback_readback_buf.read_mapped()?,
                &mut self.last_geom_feedback_requests,
            );
            self.last_geom_page_used_bits = [0u32; GeometryStreamingSystem::USED_BITS_WORDS];
            let used_bytes = GeometryStreamingSystem::USED_BITS_WORDS * 4;
            if let Ok(ubytes) = self.frame_bufs[slot]
                .geom_page_used_bits_readback_buf
                .read_mapped()
                && ubytes.len() >= used_bytes
            {
                self.last_geom_page_used_bits
                    .copy_from_slice(bytemuck::cast_slice(&ubytes[..used_bytes]));
            }
        }

        Ok(())
    }

    pub(crate) fn write_lights(&mut self, slot: usize, snapshot: &RenderSnapshot) -> Result<()> {
        let count = snapshot.scene.lights.len().min(Self::MAX_LIGHTS);
        self.active_light_count = count as u32;
        self.light_load = snapshot.scene.light_load;
        if !snapshot.scene.secondary_lights.is_empty() {
            self.frame_bufs[slot]
                .world_lights
                .write_mapped(0, bytemuck::cast_slice(&snapshot.scene.secondary_lights))?;
        }
        if count > 0 {
            // The optional proposal column follows only the live prefix.
            // Keep the shared 64-byte GpuLight stride and secondary ABI.
            let buf = &mut self.frame_bufs[slot].lights_buf;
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
            self.frame_bufs[slot].ensure_skins_capacity(
                &self.device,
                &self.deletions,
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
                dst_buffer: self.frame_bufs[slot].skins_gpu_buf.handle,
                dst_offset: 0,
                size: alloc.size,
            });
            staging.mark_submitted(cur_tl);
        }
        Ok(())
    }
}
