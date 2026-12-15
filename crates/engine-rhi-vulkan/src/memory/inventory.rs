//! Reconcile named blocks outside the allocator lock. Backend report formats
//! and placement rules stay inside the RHI.
use super::{GpuMemoryStats, MemoryClass, MemoryUsage};
use anyhow::{Context, Result, ensure};

/// Offsets and sizes describe the occupied chunk, including placement padding.
#[derive(Debug)]
pub struct GpuMemoryChunk {
    pub name: String,
    pub offset: u64,
    pub occupied_bytes: u64,
}

#[derive(Debug)]
pub struct GpuMemoryBlock {
    pub capacity_bytes: u64,
    /// Sorted by byte offset. Aliased images occupy a single chunk.
    pub chunks: Vec<GpuMemoryChunk>,
}

#[derive(Debug)]
pub struct GpuAllocationReport {
    pub stats: GpuMemoryStats,
    pub occupied_bytes: u64,
    pub padding_bytes: u64,
    pub unused_block_bytes: u64,
    pub blocks: Vec<GpuMemoryBlock>,
}

impl GpuAllocationReport {
    pub(super) fn from_snapshot(
        stats: GpuMemoryStats,
        allocator: gpu_allocator::AllocatorReport,
    ) -> Result<Self> {
        let mut total = MemoryUsage::default();
        for class in MemoryClass::ALL {
            let usage = stats.usage(class);
            total.allocations += usage.allocations;
            total.bytes += usage.bytes;
            total.device_local_bytes += usage.device_local_bytes;
        }
        ensure!(
            total.allocations == stats.live.allocations
                && total.bytes == stats.live.bytes
                && total.device_local_bytes == stats.live.device_local_bytes,
            "GPU memory class totals differ from live allocation counters"
        );
        ensure!(
            allocator.allocations.len() == stats.live.allocations as usize
                && allocator.total_capacity_bytes == stats.block_capacity_bytes,
            "GPU memory ledger differs from the allocator report"
        );
        let padding_bytes = allocator
            .total_allocated_bytes
            .checked_sub(stats.live.bytes)
            .context("GPU allocation requirements exceed occupied allocator chunks")?;
        let unused_block_bytes = allocator
            .total_capacity_bytes
            .checked_sub(allocator.total_allocated_bytes)
            .context("GPU allocator chunks exceed block capacity")?;

        let mut blocks = Vec::with_capacity(allocator.blocks.len());
        let mut entries = allocator.allocations.into_iter().enumerate();
        for block in allocator.blocks {
            let mut chunks = Vec::with_capacity(block.allocations.len());
            for index in block.allocations {
                let (actual, chunk) = entries.next().context("GPU block is missing a chunk")?;
                ensure!(
                    actual == index,
                    "invalid GPU allocation range for block {}",
                    blocks.len()
                );
                chunks.push(GpuMemoryChunk {
                    name: chunk.name,
                    offset: chunk.offset,
                    occupied_bytes: chunk.size,
                });
            }
            chunks.sort_unstable_by_key(|chunk| chunk.offset);
            let mut end = 0;
            for chunk in &chunks {
                ensure!(
                    chunk.offset >= end
                        && chunk.offset <= block.size
                        && chunk.occupied_bytes <= block.size - chunk.offset,
                    "invalid or overlapping GPU chunk '{}' in block {}",
                    chunk.name,
                    blocks.len()
                );
                end = chunk.offset + chunk.occupied_bytes;
            }
            blocks.push(GpuMemoryBlock {
                capacity_bytes: block.size,
                chunks,
            });
        }
        ensure!(
            entries.len() == 0,
            "GPU chunks missing from the block inventory"
        );
        Ok(Self {
            stats,
            occupied_bytes: allocator.total_allocated_bytes,
            padding_bytes,
            unused_block_bytes,
            blocks,
        })
    }
}
