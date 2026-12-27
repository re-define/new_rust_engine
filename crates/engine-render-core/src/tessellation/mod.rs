//! UE6-modeled crack-free Nanite Tessellation Lookup Table (`FTessellationTable`).
//!
//! Mirrors `Engine/Source/Runtime/Renderer/Private/Nanite/TessellationTable.cpp`:
//! - Regular patterns (`1 <= tz <= ty <= tx <= 14`, 560 patterns = `C(14+2, 3)`) for `PatchSplit` & `PatchRasterize`.
//! - Immediate patterns (`1 <= tz <= ty <= tx <= 8`, 120 patterns) processed through
//!   `constrain_to_cache_window` + `constrain_for_immediate_tessellation` so every micro-triangle
//!   introduces at most 1 new vertex and references only vertices within a 32-lane trailing window
//!   (`num_verts == num_tris`), enabling zero-LDS-vertex-buffer immediate dicing!
//! - Exact 15-bit fixed-point barycentric quantization (`BARYCENTRIC_MAX = 32768`) with
//!   mirror-symmetric `snap_at_edges` guaranteeing bit-identical shared edges (zero cracks).

mod remesh;
mod table;
#[cfg(test)]
mod tests;

use anyhow::Result;
use engine_rhi::{BufferCopy, BufferUsage};
use engine_rhi_vulkan::{GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice};
use std::sync::Arc;

pub const TESS_TABLE_SIZE: u32 = crate::layout::tess::TABLE_SIZE;
pub const TESS_TABLE_PO2_SIZE: u32 = crate::layout::tess::TABLE_PO2_SIZE;
pub const TESS_TABLE_IMMEDIATE_SIZE: u32 = crate::layout::tess::TABLE_IMMEDIATE_SIZE;
pub const TESS_BARYCENTRIC_MAX: u32 = crate::layout::tess::BARYCENTRIC_MAX;

/// Precomputed CPU representation of the UE6 Nanite Tessellation Table (560 regular + 120 immediate).
pub struct TessellationTableData {
    /// `2 * 16^3 = 8192` pairs `[table_offset, (num_verts << 13) | (num_tris << 22)]`.
    pub offset_table: Vec<[u32; 2]>,
    /// Packed barycentric vertices (`bx | (by << 16)`) followed by packed triangles (`i0 | (i1 << 10) | (i2 << 20)`).
    pub verts_and_indices: Vec<u32>,
}

/// GPU-resident persistent SSBO pair backing UE6 Nanite Tessellation (`TessellationTable_Offsets` + `VertsAndIndexes`).
pub struct GpuTessellationTable {
    pub offsets_buf: GpuBuffer,
    pub verts_and_indices_buf: GpuBuffer,
}

impl GpuTessellationTable {
    pub fn upload(device: &Arc<VulkanDevice>) -> Result<Self> {
        let data = TessellationTableData::global();
        let off_bytes = bytemuck::cast_slice(&data.offset_table);
        let vi_bytes = bytemuck::cast_slice(&data.verts_and_indices);

        let offsets_buf = GpuBuffer::new(
            Arc::clone(device),
            MemoryClass::Scene,
            "NaniteTessTable_Offsets",
            off_bytes.len() as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let verts_and_indices_buf = GpuBuffer::new(
            Arc::clone(device),
            MemoryClass::Scene,
            "NaniteTessTable_VertsAndIndexes",
            vi_bytes.len() as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;

        let mut staging_off = GpuBuffer::new(
            Arc::clone(device),
            MemoryClass::Upload,
            "NaniteTessTable_Offsets_Stage",
            off_bytes.len() as u64,
            BufferUsage::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        staging_off.write_mapped(0, off_bytes)?;

        let mut staging_vi = GpuBuffer::new(
            Arc::clone(device),
            MemoryClass::Upload,
            "NaniteTessTable_VI_Stage",
            vi_bytes.len() as u64,
            BufferUsage::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        staging_vi.write_mapped(0, vi_bytes)?;

        device.immediate_submit(|enc| {
            enc.copy_buffer(
                staging_off.handle,
                offsets_buf.handle,
                &[BufferCopy {
                    src_offset: 0,
                    dst_offset: 0,
                    size: off_bytes.len() as u64,
                }],
            );
            enc.copy_buffer(
                staging_vi.handle,
                verts_and_indices_buf.handle,
                &[BufferCopy {
                    src_offset: 0,
                    dst_offset: 0,
                    size: vi_bytes.len() as u64,
                }],
            );
        })?;

        Ok(Self {
            offsets_buf,
            verts_and_indices_buf,
        })
    }
}
