//! Constants consumed by both device allocations and the Slang build.
// Traditional visibility has 30 payload bits. Direct entries carry the
// GPUScene index. Wide entries use one pass bit and a compacted draw slot.
pub const VIS_DIRECT_PRIM_BITS: u32 = 13;
pub const VIS_INDEXED_PRIM_BITS: u32 = 16;
pub const LIGHT_GRID: [u32; 3] = [16, 10, 24];
pub const MAX_LIGHTS: u32 = 512;
pub const LIGHT_CELL_WORDS: u32 = MAX_LIGHTS + 1;
pub const GLOBAL_LIGHT_WORDS: u32 = 16;
pub const FOG_TILE: [u32; 2] = [160, 90];
pub const FOG_ATLAS_SIDE: u32 = 8;
// One bit per 16x16 texel tile in the 2048² fallback cascade.
pub const FAR_RECEIVER_SIDE: u32 = 128;
pub const FAR_SHADOW_RES: u32 = 2048;
const _: () = assert!(FAR_RECEIVER_SIDE > 0 && FAR_RECEIVER_SIDE.is_multiple_of(32));
pub const VSM_PAGE_WIDTHS: [f32; 5] = [8.0, 16.0, 32.0, 64.0, 128.0];
