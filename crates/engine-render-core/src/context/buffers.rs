//! Typed persistent, transient, and ping-pong history compute buffer allocation on [`RenderContext`].

use super::RenderContext;
use crate::{
    BufferKey, ComputeBuffer, GpuSystemGraph, HistorySignal, PixelHistory,
    gpu_scene::CachedComputeBuffer,
};
use anyhow::Result;
use engine_rhi::BufferUsage;
use std::any::TypeId;
use std::collections::hash_map::Entry;

impl RenderContext<'_> {
    /// A uint4 trailer records the actual submitted frame, jitter and
    /// signal kind. Ping-pong parity alone does not imply valid history.
    fn pixel_history(
        &self,
        rdg: &mut GpuSystemGraph,
        signal: HistorySignal,
        names: [&'static str; 2],
        stride: u64,
    ) -> Result<PixelHistory> {
        let t = &self.gpu_scene.viewport.targets;
        let bytes = u64::from(t.width) * u64::from(t.height) * stride + 16;
        self.compute_history(rdg, signal, names, bytes)
    }

    /// Select a frame pair by submitted frame ID. The producer is responsible
    /// for stamping the signal and rejecting stale results on the GPU.
    fn compute_history(
        &self,
        rdg: &mut GpuSystemGraph,
        signal: HistorySignal,
        names: [&'static str; 2],
        bytes: u64,
    ) -> Result<PixelHistory> {
        let ping = self.snapshot.time.frame_id as usize & 1;
        let current = self.compute_buffer(rdg, names[ping], bytes)?;
        // Look up the previous allocation only. Allocating it on a cold
        // frame creates an uninitialized buffer which appears live on reuse.
        let previous = if self.gpu_scene.viewport.view_history.accepts(signal) {
            let mut pool = self
                .gpu_scene
                .viewport
                .targets
                .compute_buffers
                .lock()
                .unwrap();
            pool.get_mut(names[ping ^ 1])
                .filter(|b| b.buffer.size == bytes)
                .map(|b| {
                    b.last_used_frame = self.snapshot.time.frame_id;
                    ComputeBuffer {
                        id: rdg.import_graphics_compute(b.buffer.handle, false),
                        address: b.buffer.device_address,
                        fresh: false,
                    }
                })
        } else {
            None
        };
        Ok(PixelHistory { previous, current })
    }

    /// Lazily allocated for this render extent. Use only in compute passes
    /// submitted on Graphics. All modules sharing a name share the same buffer.
    fn compute_buffer(
        &self,
        rdg: &mut GpuSystemGraph,
        name: &'static str,
        bytes: u64,
    ) -> Result<ComputeBuffer> {
        let usage = BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST;
        let frame_id = self.snapshot.time.frame_id;
        let mut pool = self
            .gpu_scene
            .viewport
            .targets
            .compute_buffers
            .lock()
            .unwrap();
        let (buf, fresh) = match pool.entry(name) {
            Entry::Occupied(e) => {
                let entry = e.into_mut();
                if entry.buffer.size == bytes && entry.buffer.usage.contains(usage) {
                    entry.last_used_frame = frame_id;
                    (&entry.buffer, false)
                } else {
                    // Auto-reallocate cleanly when a config toggle changes buffer size or usage.
                    let replacement = engine_rhi_vulkan::GpuBuffer::new(
                        self.gpu_scene.shared.device.clone(),
                        engine_rhi_vulkan::MemoryClass::Compute,
                        name,
                        bytes,
                        usage,
                        engine_rhi_vulkan::MemoryLocation::GpuOnly,
                    )?;
                    let old = std::mem::replace(&mut entry.buffer, replacement);
                    entry.last_used_frame = frame_id;
                    let retire_tl = self
                        .gpu_scene
                        .shared
                        .device
                        .graphics_timeline_value
                        .load(std::sync::atomic::Ordering::Relaxed)
                        + engine_rhi_vulkan::MAX_FRAMES_IN_FLIGHT as u64;
                    self.gpu_scene.shared.deletions.push(retire_tl, old);
                    (&entry.buffer, true)
                }
            }
            Entry::Vacant(e) => {
                let inserted = e.insert(CachedComputeBuffer {
                    buffer: engine_rhi_vulkan::GpuBuffer::new(
                        self.gpu_scene.shared.device.clone(),
                        engine_rhi_vulkan::MemoryClass::Compute,
                        name,
                        bytes,
                        usage,
                        engine_rhi_vulkan::MemoryLocation::GpuOnly,
                    )?,
                    last_used_frame: frame_id,
                });
                (&inserted.buffer, true)
            }
        };
        let id = if fresh {
            rdg.track_buffer(buf.handle)
        } else {
            rdg.import_graphics_compute(buf.handle, false)
        };
        Ok(ComputeBuffer {
            id,
            address: buf.device_address,
            fresh,
        })
    }

    /// Strongly-typed persistent compute buffer for composite header+payload layouts.
    pub fn compute_buffer_bytes<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        key: BufferKey<T>,
        bytes: u64,
    ) -> Result<ComputeBuffer> {
        self.verify_buffer_type(key.name, key.type_id())?;
        self.compute_buffer(rdg, key.name, bytes)
    }

    /// Strongly-typed single-frame transient scratch buffer backed by `TransientBufferPool`.
    pub fn transient_buffer_typed<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        key: BufferKey<T>,
        count: u64,
    ) -> Result<ComputeBuffer> {
        self.verify_buffer_type(key.name, key.type_id())?;
        self.transient_buffer_allocation(
            rdg,
            key.name,
            count.saturating_mul(key.stride_bytes()),
            false,
        )
    }

    /// Strongly-typed single-frame transient scratch buffer for composite header+payload layouts.
    pub fn transient_buffer_bytes<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        key: BufferKey<T>,
        bytes: u64,
    ) -> Result<ComputeBuffer> {
        self.verify_buffer_type(key.name, key.type_id())?;
        self.transient_buffer_allocation(rdg, key.name, bytes, false)
    }

    /// Strongly-typed single-frame indirect/work queue backed by `TransientBufferPool`.
    pub fn transient_queue_bytes<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        key: BufferKey<T>,
        bytes: u64,
    ) -> Result<ComputeBuffer> {
        self.verify_buffer_type(key.name, key.type_id())?;
        self.transient_buffer_allocation(rdg, key.name, bytes, true)
    }

    /// Strongly-typed ping-pong pixel history pair (`width * height * size_of::<T>() + 16`).
    pub fn pixel_history_typed<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        signal: HistorySignal,
        keys: [BufferKey<T>; 2],
    ) -> Result<PixelHistory> {
        self.verify_buffer_type(keys[0].name, keys[0].type_id())?;
        self.verify_buffer_type(keys[1].name, keys[1].type_id())?;
        self.pixel_history(
            rdg,
            signal,
            [keys[0].name, keys[1].name],
            keys[0].stride_bytes(),
        )
    }

    /// Strongly-typed ping-pong compute history pair for composite header+payload layouts.
    pub fn compute_history_bytes<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        signal: HistorySignal,
        keys: [BufferKey<T>; 2],
        bytes: u64,
    ) -> Result<PixelHistory> {
        self.verify_buffer_type(keys[0].name, keys[0].type_id())?;
        self.verify_buffer_type(keys[1].name, keys[1].type_id())?;
        self.compute_history(rdg, signal, [keys[0].name, keys[1].name], bytes)
    }

    /// Strongly-typed sparse ping-pong history cleared on first use or discontinuity.
    pub fn sparse_history_typed<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        signal: HistorySignal,
        keys: [BufferKey<T>; 2],
        count: u64,
        init: &'static str,
    ) -> Result<PixelHistory> {
        let pair = self.compute_history_bytes(
            rdg,
            signal,
            keys,
            count.saturating_mul(keys[0].stride_bytes()),
        )?;
        if pair.current.fresh || pair.previous.is_none() {
            pair.current.clear(rdg, init);
        }
        Ok(pair)
    }

    #[inline]
    fn verify_buffer_type(&self, name: &'static str, ty: TypeId) -> Result<()> {
        #[cfg(debug_assertions)]
        {
            let mut types = self
                .gpu_scene
                .viewport
                .targets
                .compute_buffer_types
                .lock()
                .unwrap();
            let expected = *types.entry(name).or_insert(ty);
            anyhow::ensure!(
                expected == ty,
                "typed GPU buffer `{name}` accessed with mismatched element TypeId"
            );
        }
        #[cfg(not(debug_assertions))]
        let _ = (name, ty);
        Ok(())
    }

    fn transient_buffer_allocation(
        &self,
        rdg: &mut GpuSystemGraph,
        name: &'static str,
        bytes: u64,
        indirect: bool,
    ) -> Result<ComputeBuffer> {
        let mut usage = BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST;
        if indirect {
            usage |= BufferUsage::INDIRECT_BUFFER;
        }
        self.gpu_scene
            .viewport
            .targets
            .transient_buffers
            .lock()
            .unwrap()
            .acquire(&self.gpu_scene.shared.device, rdg, name, bytes, usage)
    }
}
