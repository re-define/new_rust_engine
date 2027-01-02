//! Shared storage for compacted triangle clusters, templates and bottom-level
//! acceleration structures. Each owner has a separate pool and chooses its
//! slab sizes. CLAS and templates share only the cursor readback ring.

use anyhow::{Context, Result, ensure};
use engine_rhi::{BufferHandle, BufferUsage, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation,
    VulkanDevice,
};
use std::sync::Arc;

/// Fixed per-pool host-mapped ring of 16-byte slab cursor readback slots (`MAX_FRAMES_IN_FLIGHT`).
/// Keeps `MemoryClass::Readback` allocation counts invariant across streaming slab growth.
#[derive(Default)]
pub(crate) struct SlabCursorReadbackPool {
    buffers: Option<[GpuBuffer; MAX_FRAMES_IN_FLIGHT]>,
    free_slots: Vec<u32>,
    pending_free: Vec<(u64, u32)>,
    next_slot: u32,
}

impl SlabCursorReadbackPool {
    pub(crate) const STRIDE_BYTES: u64 = 16;
    const MAX_SLOTS: u32 = 1_024;

    pub(crate) fn ensure(&mut self, d: &Arc<VulkanDevice>, tag: &str) -> Result<()> {
        if self.buffers.is_some() {
            return Ok(());
        }
        let bytes = u64::from(Self::MAX_SLOTS) * Self::STRIDE_BYTES;
        let zeros = vec![0u8; bytes as usize];
        let mut bufs = Vec::with_capacity(MAX_FRAMES_IN_FLIGHT);
        for slot in 0..MAX_FRAMES_IN_FLIGHT {
            let mut rb = GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::Readback,
                &format!("{tag}_{slot}"),
                bytes,
                BufferUsage::STORAGE_BUFFER,
                MemoryLocation::GpuToCpu,
            )?;
            rb.write_mapped(0, &zeros)?;
            bufs.push(rb);
        }
        self.buffers = Some(bufs.try_into().ok().unwrap());
        Ok(())
    }

    pub(crate) fn reclaim(&mut self, cur_tl: u64) {
        let mut i = 0;
        while i < self.pending_free.len() {
            if self.pending_free[i].0 <= cur_tl {
                let (_, slot) = self.pending_free.swap_remove(i);
                self.free_slots.push(slot);
            } else {
                i += 1;
            }
        }
    }

    fn alloc_slot(&mut self, tag: &str) -> Result<u32> {
        let bufs = self
            .buffers
            .as_mut()
            .context("missing slab cursor readback ring")?;
        let slot = self.free_slots.last().copied().unwrap_or(self.next_slot);
        ensure!(
            slot < Self::MAX_SLOTS,
            "{tag} cursor readback pool exhausted ({} live slabs)",
            Self::MAX_SLOTS
        );
        // Claim the slot only after every frame's stale cursor has been cleared.
        let byte_off = (u64::from(slot) * Self::STRIDE_BYTES) as usize;
        for rb in bufs {
            rb.write_mapped(byte_off, &0u32.to_le_bytes())?;
        }
        if self.free_slots.pop().is_none() {
            self.next_slot += 1;
        }
        Ok(slot)
    }

    fn read_slot(&self, flight: usize, slot: u32) -> Result<u32> {
        let bufs = self
            .buffers
            .as_ref()
            .context("missing slab cursor readback ring")?;
        let off = (u64::from(slot) * Self::STRIDE_BYTES) as usize;
        let bytes = bufs[flight].read_mapped()?;
        let word = bytes
            .get(off..off + 4)
            .context("slab cursor outside readback ring")?;
        Ok(u32::from_le_bytes(word.try_into()?))
    }

    pub(crate) fn handle(&self, flight_slot: usize) -> BufferHandle {
        self.buffers.as_ref().unwrap()[flight_slot].handle
    }

    pub(crate) fn base_bda(&self, flight_slot: usize) -> u64 {
        self.buffers.as_ref().unwrap()[flight_slot].device_address
    }

    pub(crate) fn slot_bda(&self, flight_slot: usize, slot: u32) -> u64 {
        self.base_bda(flight_slot) + u64::from(slot) * Self::STRIDE_BYTES
    }

    pub(crate) fn declare(
        &self,
        frame: &mut dyn ResourceAuditFrame,
        site: ResourceSiteDesc,
    ) -> Result<()> {
        if let Some(bufs) = self.buffers.as_ref() {
            for rb in bufs {
                frame.audit_buffer(rb.handle, site, false)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SlabLayout {
    pub align: u64,
    pub sizes: [u64; 2],
    pub storage_tag: &'static str,
    pub cursor_tag: &'static str,
}

pub(crate) struct Slab {
    pub id: u32,
    pub storage: GpuBuffer,
    pub base_bda: u64,
    pub capacity_blocks: u32,
    pub cursor_gpu: GpuBuffer,
    pub cursor_slot: u32,
    pub live_refs: u32,
    pub needs_init: bool,
    confirmed_blocks: u32,
    in_flight_upper_blocks: [u32; MAX_FRAMES_IN_FLIGHT],
}

impl Slab {
    fn new(
        d: &Arc<VulkanDevice>,
        readback: &mut SlabCursorReadbackPool,
        id: u32,
        layout: SlabLayout,
        blocks: u32,
    ) -> Result<Self> {
        let SlabLayout {
            align,
            sizes,
            storage_tag,
            cursor_tag,
        } = layout;
        let min_bytes = u64::from(blocks)
            .checked_mul(align)
            .and_then(u64::checked_next_power_of_two)
            .context("slab size overflow")?;
        let slab_bytes = sizes[usize::from(id != 0)].max(min_bytes);
        let capacity_blocks =
            u32::try_from(slab_bytes / align).context("slab exceeds GPU cursor range")?;
        let storage = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            &format!("{storage_tag}_{id}"),
            slab_bytes
                .checked_add(align)
                .context("slab padding overflow")?,
            BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let base_bda = storage
            .device_address
            .checked_next_multiple_of(align)
            .context("slab address overflow")?;
        let cursor_gpu = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            &format!("{cursor_tag}_{id}"),
            16,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        Ok(Self {
            id,
            storage,
            base_bda,
            capacity_blocks,
            cursor_gpu,
            cursor_slot: readback.alloc_slot(cursor_tag)?,
            confirmed_blocks: 0,
            in_flight_upper_blocks: [0; MAX_FRAMES_IN_FLIGHT],
            live_refs: 0,
            needs_init: true,
        })
    }

    fn available(&self) -> u32 {
        self.in_flight_upper_blocks.iter().fold(
            self.capacity_blocks.saturating_sub(self.confirmed_blocks),
            |free, &reserved| free.saturating_sub(reserved),
        )
    }
}

#[derive(Default)]
pub(crate) struct SlabPool {
    pub slabs: Vec<Slab>,
    active: Option<usize>,
    next_id: u32,
}

impl SlabPool {
    pub fn handles(&self) -> impl Iterator<Item = BufferHandle> + '_ {
        self.slabs.iter().map(|slab| slab.storage.handle)
    }

    pub fn declare(
        &self,
        frame: &mut dyn ResourceAuditFrame,
        site: ResourceSiteDesc,
    ) -> Result<()> {
        for slab in &self.slabs {
            frame.audit_buffer(slab.storage.handle, site, false)?;
            frame.audit_buffer(slab.cursor_gpu.handle, site, false)?;
        }
        Ok(())
    }

    pub fn poll_completed(
        &mut self,
        frame_slot: usize,
        readback: &SlabCursorReadbackPool,
    ) -> Result<()> {
        let flight = frame_slot % MAX_FRAMES_IN_FLIGHT;
        for slab in &mut self.slabs {
            let cursor = readback.read_slot(flight, slab.cursor_slot)?;
            slab.confirmed_blocks = slab.confirmed_blocks.max(cursor);
            slab.in_flight_upper_blocks[flight] = 0;
        }
        Ok(())
    }

    // Prefer the current slab, then the tightest fit. Slot ownership is
    // maintained by the caller, which knows the page or asset being built.
    pub fn reserve(
        &mut self,
        d: &Arc<VulkanDevice>,
        readback: &mut SlabCursorReadbackPool,
        layout: SlabLayout,
        bytes: u64,
        flight: usize,
    ) -> Result<usize> {
        ensure!(
            layout.align != 0 && flight < MAX_FRAMES_IN_FLIGHT,
            "invalid slab reservation"
        );
        let blocks = u32::try_from(bytes.div_ceil(layout.align))
            .context("slab request exceeds GPU block range")?;
        let selected = self
            .active
            .filter(|&idx| self.slabs[idx].available() >= blocks)
            .or_else(|| {
                self.slabs
                    .iter()
                    .enumerate()
                    .map(|(idx, slab)| (idx, slab.available()))
                    .filter(|&(_, free)| free >= blocks)
                    .min_by_key(|&(_, free)| free)
                    .map(|(idx, _)| idx)
            });
        let idx = if let Some(idx) = selected {
            idx
        } else {
            let next = self.next_id.checked_add(1).context("slab ID exhausted")?;
            let slab = Slab::new(d, readback, self.next_id, layout, blocks)?;
            self.slabs.push(slab);
            self.next_id = next;
            self.slabs.len() - 1
        };
        self.active = Some(idx);
        self.slabs[idx].in_flight_upper_blocks[flight] += blocks;
        Ok(idx)
    }

    pub fn release(&mut self, id: u32) -> bool {
        let Some(slab) = self.slabs.iter_mut().find(|s| s.id == id) else {
            return false;
        };
        slab.live_refs = slab.live_refs.saturating_sub(1);
        true
    }

    pub fn retire_empty(
        &mut self,
        retire: u64,
        readback: &mut SlabCursorReadbackPool,
        deferred: &DeferredDeletionQueue,
    ) {
        let mut i = 0;
        while i < self.slabs.len() {
            if self.slabs[i].live_refs != 0 || self.active == Some(i) {
                i += 1;
                continue;
            }
            let dead = self.slabs.swap_remove(i);
            if self.active == Some(self.slabs.len()) {
                self.active = Some(i);
            }
            readback.pending_free.push((retire, dead.cursor_slot));
            deferred.push(retire, dead);
        }
    }
}
