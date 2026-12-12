//! Constants consumed by both device allocations and the Slang build.
pub const LIGHT_GRID: [u32; 3] = [16, 10, 24];
pub const MAX_LIGHTS: u32 = 512;
pub const LIGHT_CELL_WORDS: u32 = MAX_LIGHTS + 1;
pub const GLOBAL_LIGHT_WORDS: u32 = 16;
pub const FOG_TILE: [u32; 2] = [160, 90];
pub const FOG_ATLAS_SIDE: u32 = 8;
pub const VSM_PAGE_WIDTHS: [f32; 5] = [8.0, 16.0, 32.0, 64.0, 128.0];
