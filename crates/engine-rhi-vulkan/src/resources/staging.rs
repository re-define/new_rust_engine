use crate::device::VulkanDevice;
use crate::resources::{DeferredDeletionQueue, GpuBuffer};
use crate::{MemoryClass, MemoryLocation};
use anyhow::Result;
use engine_rhi::{BufferHandle, BufferUsage, StagingCopyCmd};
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
        let count = self
            .retirements
            .partition_point(|&(tl, _)| tl <= completed_timeline);
        if count > 0 {
            self.tail = self.tail.max(self.retirements[count - 1].1);
            self.retirements.drain(..count);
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
        // Vulkan offsets are physical. After wrapping at a non-aligned capacity,
        // aligning the monotonic cursor itself can produce a misaligned offset.
        let physical = self.head % self.capacity;
        let aligned = physical.checked_next_multiple_of(align.max(16));
        let (start, phys_off) = match aligned {
            Some(a) if a <= self.capacity - size => (self.head + (a - physical), a),
            _ => (self.head + (self.capacity - physical), 0),
        };
        let end = start + size;
        // In an empty ring, alignment and wrap padding have no outstanding owner.
        // Retire that padding immediately so a capacity-sized write can make progress.
        let tail = if self.head == self.tail {
            start
        } else {
            self.tail
        };
        if end - tail > self.capacity {
            return Ok(None);
        }

        self.buffer.write_mapped(phys_off as usize, data)?;
        self.head = end;
        self.tail = tail;
        Ok(Some(StagingAllocation {
            buffer: self.buffer.handle,
            offset: phys_off,
            size,
        }))
    }

    /// A required upload cannot be deferred when optional streaming fills the ring.
    /// Keep any spill buffer alive until the same frame timeline as a ring allocation.
    pub fn stage_required(
        &mut self,
        dst_buffer: BufferHandle,
        bytes: &[u8],
        timeline: u64,
        deletions: &DeferredDeletionQueue,
        copies: &mut Vec<StagingCopyCmd>,
    ) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let (src_buffer, src_offset) = if let Some(alloc) = self.allocate_and_write(bytes, 16)? {
            self.mark_submitted(timeline);
            (alloc.buffer, alloc.offset)
        } else {
            let mut spill = GpuBuffer::new(
                Arc::clone(&self.buffer.device),
                MemoryClass::Upload,
                "RequiredUploadOverflow",
                bytes.len() as u64,
                BufferUsage::TRANSFER_SRC,
                MemoryLocation::CpuToGpu,
            )?;
            spill.write_mapped(0, bytes)?;
            let handle = spill.handle;
            deletions.push(timeline, spill);
            (handle, 0)
        };
        copies.push(StagingCopyCmd {
            src_buffer,
            src_offset,
            dst_buffer,
            dst_offset: 0,
            size: bytes.len() as u64,
        });
        Ok(())
    }

    pub fn mark_submitted(&mut self, timeline_value: u64) {
        if let Some((timeline, end)) = self.retirements.last_mut() {
            debug_assert!(timeline_value >= *timeline);
            if timeline_value == *timeline {
                *end = self.head;
                return;
            }
        }
        self.retirements.push((timeline_value, self.head));
    }

    /// Remaining free bytes in the ring buffer available before wrapping into unretired GPU reads.
    #[inline]
    pub fn available_bytes(&self) -> u64 {
        self.capacity
            .saturating_sub(self.head.saturating_sub(self.tail))
    }
}
