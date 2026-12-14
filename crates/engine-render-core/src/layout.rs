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

// GPU traversal counter offsets, following the eight recovery levels.
pub const STAT_CELL_REJECT: usize = 164;
pub const STAT_INSTANCE_DEFER: usize = 165;
pub const STAT_INSTANCE_RECOVER: usize = 166;
pub const STAT_SIMPLE_NODES: usize = 167;
pub const STAT_COMPLEX_NODES: usize = 168;
pub const STAT_DOUBLE_GROUPS: usize = 169;
pub const STAT_RANGE_CLUSTERS: usize = 170;
pub const STAT_QUEUE_OVERFLOW: usize = 171;
pub const STAT_STREAM_REQUESTS: usize = 172;
pub const STAT_SHADOW_SHARED: usize = 173;
pub const STAT_CELL_HIZ: usize = 174;
pub const STAT_SHADOW_SPILL: usize = 175;
pub const DAG_SHADOW_NODES: u32 = 176;
pub const DAG_SHADOW_RANGES: u32 = 208;
// The disk layout reserves bits 4..15 in flags. Rebuilt at page install,
// below the child page index and independent of the streaming-leaf bit.
pub const DAG_BRICK_JOINT_SHIFT: u32 = 4;
pub const DAG_RANGE_WIDTH: u32 = 4;
pub const DAG_CELL_WIDTH: u32 = 32;
pub const DAG_ROW_GROUPS: u32 = 32_768;
pub const DAG_TRI_LIMIT: u32 = 524_288;
pub const DAG_BRICK_LIMIT: u32 = 524_288;
pub const DAG_FANOUT: u32 = 8;
const _: () = assert!(DAG_FANOUT * DAG_FANOUT == 64 && 64u32.is_multiple_of(DAG_RANGE_WIDTH));
