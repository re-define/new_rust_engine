use crate::device::VulkanDevice;
use crate::resources::GpuBuffer;
use crate::{MemoryClass, MemoryLocation};
use anyhow::Result;
use engine_rhi::{BufferHandle, BufferUsage};
use std::sync::Arc;

/// Persistent host-mapped staging ring buffer for zero-allocation DMA uploads
/// via the Dedicated Transfer Queue. Uses monotonic 64-bit head/tail cursors
/// so full-wrap boundary allocations can never alias or overwrite live bytes.
pub struct StagingRingBuffer {
    pub buffer: GpuBuffer,
    pub capacity: u64,
    /// Monotonic total bytes advanced (including alignment & wrap padding).
    pub head: u64,
    /// Monotonic total bytes retired by completed GPU timeline submissions.
    pub tail: u64,
    /// Pending retirements `(timeline_value, monotonic_head_after_submit)`.
    retirements: Vec<(u64, u64)>,
}

#[derive(Clone, Copy, Debug)]
pub struct StagingAllocation {
    pub buffer: BufferHandle,
    pub offset: u64,
    pub size: u64,
}

impl StagingRingBuffer {
    pub fn new(device: Arc<VulkanDevice>, capacity_bytes: u64) -> Result<Self> {
        let buffer = GpuBuffer::new(
            device,
            MemoryClass::Upload,
            "StagingRingBuffer",
            capacity_bytes,
            BufferUsage::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        Ok(Self {
            buffer,
            capacity: capacity_bytes,
            head: 0,
            tail: 0,
            retirements: Vec::new(),
        })
    }

    pub fn reclaim(&mut self, completed_timeline: u64) {
        let mut i = 0;
        while i < self.retirements.len() {
            if self.retirements[i].0 <= completed_timeline {
                self.tail = self.tail.max(self.retirements[i].1);
                i += 1;
            } else {
                break;
            }
        }
        if i > 0 {
            self.retirements.drain(0..i);
        }
    }

    pub fn allocate_and_write(
        &mut self,
        data: &[u8],
        align: u64,
    ) -> Result<Option<StagingAllocation>> {
        let size = data.len() as u64;
        if size == 0 || size > self.capacity {
            return Ok(None);
        }
        let align = align.max(16);
        let aligned_head = self.head.next_multiple_of(align);
        let mut phys_off = aligned_head % self.capacity;
        let start = if phys_off + size > self.capacity {
            let pad = self.capacity - phys_off;
            phys_off = 0;
            aligned_head + pad
        } else {
            aligned_head
        };
        let end = start + size;
        if end.saturating_sub(self.tail) > self.capacity {
            return Ok(None);
        }

        self.buffer.write_mapped(phys_off as usize, data)?;
        self.head = end;
        Ok(Some(StagingAllocation {
            buffer: self.buffer.handle,
            offset: phys_off,
            size,
        }))
    }

    pub fn mark_submitted(&mut self, timeline_value: u64) {
        self.retirements.push((timeline_value, self.head));
    }

    /// Remaining free bytes in the ring buffer available before wrapping into unretired GPU reads.
    #[inline]
    pub fn available_bytes(&self) -> u64 {
        self.capacity
            .saturating_sub(self.head.saturating_sub(self.tail))
    }
}
