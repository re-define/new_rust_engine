//! Virtual texture descriptor ABI, SVT tile key / page entry bit-packing, refinement fade, and bias.

use crate::layout::svt::{COORD_BITS, MIP_BITS, MIP_SHIFT, SLOT_BITS, SLOT_SHIFT};
use bytemuck::{Pod, Zeroable};
use engine_assets::SVT_TILE_INNER;

pub const VT_FLAG_SRGB: u32 = 1 << 0;
pub const VT_FLAG_NORMAL_MAP: u32 = 1 << 1;
pub const VT_FLAG_UV_LUT: u32 = 1 << 2;
pub const VT_FLAG_RESIDENT: u32 = 1 << 3;
pub const VT_FLAG_HW_SRGB: u32 = 1 << 4;
pub const VT_FLAG_BC5: u32 = 1 << 5;
pub const VT_FLAG_TILED_SVT: u32 = 1 << 6;

#[inline]
pub const fn pack_vt_flags(base_flags: u32, atlas_tiles_per_row: u32, vt_id: u32) -> u32 {
    (base_flags & 0xFF) | ((atlas_tiles_per_row & 0xFF) << 8) | ((vt_id & 0xFFF) << 16)
}

const _: () = assert!(
    engine_assets::SVT_MAX_DIMENSION == SVT_TILE_INNER << COORD_BITS
        && COORD_BITS < (1 << MIP_BITS)
        && MIP_BITS == 4
);

/// Zero is the empty feedback slot. Invalid inputs may not wrap around to another page.
#[inline]
pub const fn pack_svt_tile_key(vt_id: u32, mip: u32, tx: u32, ty: u32) -> u32 {
    if vt_id >= 1 << SLOT_BITS
        || mip >= 1 << MIP_BITS
        || tx >= 1 << COORD_BITS
        || ty >= 1 << COORD_BITS
    {
        return 0;
    }
    ((vt_id << SLOT_SHIFT) | (mip << MIP_SHIFT) | (ty << COORD_BITS) | tx) + 1
}

#[inline]
pub const fn unpack_svt_tile_key(key: u32) -> Option<(u32, u32, u32, u32)> {
    if key == 0 || key > 1 << (SLOT_SHIFT + SLOT_BITS) {
        return None;
    }
    let raw = key - 1;
    let coord_mask = (1 << COORD_BITS) - 1;
    Some((
        raw >> SLOT_SHIFT,
        (raw >> MIP_SHIFT) & ((1 << MIP_BITS) - 1),
        raw & coord_mask,
        (raw >> COORD_BITS) & coord_mask,
    ))
}

#[inline]
pub const fn pack_svt_page_entry(phys_tx: u32, phys_ty: u32, resident_mip: u32) -> u32 {
    (phys_tx & 0xFF) | ((phys_ty & 0xFF) << 8) | ((resident_mip & 0xF) << 16) | (1 << 20)
}

// Keep the physical binding in bits 0..20. The rest is transient, never
// serialized. A refinement records the previous *virtual mip*, not a stale
// atlas address. Slang follows that ancestor in the current page table.
pub(super) const PRIOR_MIP_SHIFT: u32 = 21;
pub(super) const FADE_SHIFT: u32 = 25;
pub(super) const FADE_STEPS: u32 = 8;
pub(super) const TILE_GRACE: u64 = 15;
const _: () = assert!(FADE_STEPS <= TILE_GRACE as u32 && FADE_STEPS <= 16);

pub(super) fn advance_refinement(previous: u32, current: u32) -> u32 {
    if previous & (1 << 20) == 0 {
        return current;
    }
    let prev_mip = (previous >> 16) & 15;
    let mip = (current >> 16) & 15;
    let remaining = previous >> FADE_SHIFT;
    let prior = (previous >> PRIOR_MIP_SHIFT) & 15;
    let (from, left) = if mip < prev_mip {
        // Two levels can arrive in quick succession. Start at whichever
        // ancestor was contributing most before this upload.
        let from = if remaining > FADE_STEPS / 2 {
            prior
        } else {
            prev_mip
        };
        (from, FADE_STEPS - 1)
    } else if mip == prev_mip && remaining > 1 {
        (prior, remaining - 1)
    } else {
        return current;
    };
    current | (from << PRIOR_MIP_SHIFT) | (left << FADE_SHIFT)
}

pub(super) fn next_bias(bias: f32, visible: usize, locked: usize, capacity: u32) -> f32 {
    if capacity == 0 || locked as f32 > 0.65 * capacity as f32 {
        return 0.0;
    }
    (bias + 0.2 * (visible as f32 / capacity as f32 - 0.95)).clamp(0.0, 4.0)
}

/// 64-byte GPU Virtual Texture Descriptor matching `GpuVtDescriptor` in `shaders/virtual_texture.slang`.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVtDescriptor {
    /// Bindless `gTextures[]` slot: direct `GpuImage` slot OR SVT physical pool atlas slot.
    pub physical_slot: u32,
    pub width: u32,
    pub height: u32,
    /// Direct mip count OR SVT pyramid mip count (`root_mip + 1`).
    pub mip_levels: u32,
    /// Collision-free base index into `svt_page_table_buf` (`0` for direct textures).
    pub vt_page_base: u32,
    pub cutoff: u32,
    pub _pad: u32,
    /// Low 8b: `VT_FLAG_*`, bits 8..15: `atlas_tiles_per_row`, bits 16..27: `vt_id`.
    pub flags: u32,
    /// Per-mip response packed in pairs, little endian.
    pub response: [u16; 16],
}
const _: () = assert!(std::mem::size_of::<GpuVtDescriptor>() == 64);

#[derive(Clone, Copy, Debug, Default)]
pub struct SvtRuntimeStats {
    pub tiles_resident: u32,
    pub tiles_capacity: u32,
    pub tiles_uploaded_this_frame: u32,
    pub runtime_tiles_uploaded: u32,
    pub cache_hits: u64,
    pub misses: u32,
    pub evicted: u32,
    pub feedback_unique_requests: u32,
    pub residency_mip_bias: f32,
    pub vtex_cache_hits: u32,
    pub vtex_cache_misses: u32,
}
