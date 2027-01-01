//! Zero-dependency single-source-of-truth GPU ABI layout constants shared across CPU crates
//! (`engine-assets`, `engine-world`, `engine-hud`, `engine-render-api`, `engine-render-core`,
//! `engine-shader-build`, and `render-*`) and the generated `engine_layout.slang` shader header.

/// Set zero is shared by all render pipelines. Array order fixes sampler slots.
/// Vulkan translates each kind to device settings. Slang gets matching names.
pub mod bindless;

/// Canonical cluster DAG limits shared by the offline baker, page budgets,
/// mesh shaders, and software compute rasterizers.
/// Local indices are `u8`; visibility stores 7 bits of triangle ID.
pub mod dag_limits {
    pub const MAX_MESHLET_VERTS: usize = 128;
    pub const MAX_MESHLET_TRIS: usize = 128;
    pub const MAX_BVH_FANOUT: usize = 8;
    const _: () = assert!(MAX_MESHLET_VERTS <= 256 && MAX_MESHLET_TRIS <= 128);
}

// Traditional visibility has 30 payload bits. Direct entries carry the
// GPUScene index. Wide entries use one pass bit and a compacted draw slot.
pub const VIS_DIRECT_PRIM_BITS: u32 = 13;
pub const VIS_INDEXED_PRIM_BITS: u32 = 16;
// A wide visibility entry stores the instance and the segment number together.
// The same draw may still take the direct path for its first primitives.
const _: () = assert!(
    VIS_DIRECT_PRIM_BITS <= VIS_INDEXED_PRIM_BITS
        && (30 - VIS_DIRECT_PRIM_BITS) + (29 - VIS_INDEXED_PRIM_BITS) <= u32::BITS
);
/// Persistent Two-Ended GPUScene capacity: dynamic entities grow up from `0`,
/// static/FastGeo blocks grow down from `GPU_MAX_INSTANCES`.
pub const GPU_MAX_INSTANCES: u32 = 131_072;
/// Persistent Mesh Table capacity (`GpuMeshTableEntry[GPU_MAX_MESHES]`).
pub const GPU_MAX_MESHES: usize = 4_096;
/// Maximum GPU skin palette matrices uploaded per frame slot.
pub const GPU_MAX_SKIN_MATRICES: usize = 262_144;
/// Eight float4 surface controls, three linear-RGB palette rows and one blend weight.
pub const WORLD_SURFACE_BYTES: usize = 168;
/// Minimum world bounding radius for Far Shadow Cascade casters (consistent across CPU & GPU).
pub const FAR_SHADOW_MIN_RADIUS_M: f32 = 5.0;
/// Edge length in display pixels shared by the CPU binning step and one HUD workgroup.
pub const HUD_TILE_SIZE: u32 = 16;
/// Each 128×128 slice occupies one frame of an 8×8 Sobol atlas.
pub const NOISE_TILE_SIDE: u32 = 128;
pub const NOISE_FRAMES_PER_ROW: u32 = 8;
pub const NOISE_ATLAS_SIDE: u32 = NOISE_TILE_SIDE * NOISE_FRAMES_PER_ROW;
/// Match the far face of the last froxel in CPU light selection.
pub const LIGHT_GRID_FAR_METRES: u32 = 650;
pub const LIGHT_GRID: [u32; 3] = [16, 10, 24];
// Each 32-lane group covers one froxel. A lane compacts adjacent mask
// words to a stable index range. A cell can hold every light, even if all
// influence spheres overlap and the list crosses the 1024-light boundary.
pub const LIGHT_INDEX_BITS: u32 = 11;
pub const MAX_LIGHTS: u32 = 1 << LIGHT_INDEX_BITS;
pub const LIGHT_CELL_WORDS: u32 = 1 + MAX_LIGHTS.div_ceil(32 / LIGHT_INDEX_BITS);
const _: () = assert!(MAX_LIGHTS.is_multiple_of(32 * 32));
pub const GLOBAL_LIGHT_WORDS: u32 = 16;
pub const LIGHT_PARENT_WIDTH: u32 = 4;
pub const LIGHT_PARENTS: [u32; 3] = [
    LIGHT_GRID[0].div_ceil(LIGHT_PARENT_WIDTH),
    LIGHT_GRID[1].div_ceil(LIGHT_PARENT_WIDTH),
    LIGHT_GRID[2].div_ceil(LIGHT_PARENT_WIDTH),
];
pub const LIGHT_GRID_CELLS: u32 = LIGHT_GRID[0] * LIGHT_GRID[1] * LIGHT_GRID[2];
pub const LIGHT_GRID_WORDS: u32 = LIGHT_GRID_CELLS * LIGHT_CELL_WORDS
    + GLOBAL_LIGHT_WORDS
    + LIGHT_PARENTS[0] * LIGHT_PARENTS[1] * LIGHT_PARENTS[2] * (MAX_LIGHTS / 32);

const _: () = assert!(LIGHT_GRID_WORDS <= u32::MAX / 4);
// One bit per 16x16 texel tile in the 2048² fallback cascade.
pub const FAR_RECEIVER_SIDE: u32 = 128;
pub const FAR_SHADOW_RES: u32 = 2048;
const _: () = assert!(FAR_RECEIVER_SIDE > 0 && FAR_RECEIVER_SIDE.is_multiple_of(32));
pub const VSM_PAGE_WIDTHS: [f32; 5] = [8.0, 16.0, 32.0, 64.0, 128.0];

// The disk layout reserves bits 4..15 in flags. Rebuilt at page install,
// below the child page index and independent of the streaming-leaf bit.
pub const DAG_BRICK_JOINT_SHIFT: u32 = 4;
pub const DAG_RANGE_WIDTH: u32 = 4;
pub const DAG_CELL_WIDTH: u32 = 32;
pub const DAG_ROW_GROUPS: u32 = 32_768;
/// VisBuffer64 reserves 21 bits per triangle queue (pass and HW/SW are separate).
pub const DAG_TRI_LIMIT: u32 = 1 << 21;
/// Hardware hits identify a job and one of up to 128 occupied cells.
pub const DAG_BRICK_LIMIT: u32 = 1 << 21;
pub const DAG_FANOUT: u32 = layout_word(dag_limits::MAX_BVH_FANOUT);
pub const DAG_MAX_VERTICES: u32 = layout_word(dag_limits::MAX_MESHLET_VERTS);
pub const DAG_MAX_TRIANGLES: u32 = layout_word(dag_limits::MAX_MESHLET_TRIS);
const _: () = assert!(DAG_FANOUT * DAG_FANOUT == 64 && 64u32.is_multiple_of(DAG_RANGE_WIDTH));

pub const GEOM_ROOT_BANK_PAGES: u32 = 512;
pub const GEOM_STREAM_BANK_PAGES: u32 = 256;
pub const GEOM_MAX_STREAM_PAGES: u32 = 2048;
const _: () = assert!(
    GEOM_MAX_STREAM_PAGES.is_multiple_of(32)
        && GEOM_MAX_STREAM_PAGES.is_multiple_of(GEOM_STREAM_BANK_PAGES)
);
pub const MATERIAL_MODEL_COUNT: usize = 6;
pub const MATERIAL_PBR_EXTENDED: usize = MATERIAL_MODEL_COUNT;
pub const MATERIAL_BIN_COUNT: usize = MATERIAL_MODEL_COUNT + 1;

// Narrow host array dimensions only after checking the Slang uint range.
const fn layout_word(value: usize) -> u32 {
    assert!(value <= u32::MAX as usize);
    value as u32
}

// Keep Rust index types (usize) and GPU fields (u32) while generating one Slang header.
macro_rules! shared_constants {
    ($prefix:literal; $($name:ident: $ty:ty = $value:expr;)+) => {
        $(
            pub const $name: $ty = $value;
            const _: () = assert!($name as u128 <= u32::MAX as u128);
        )+
        pub const SLANG: &[(&str, u32)] = &[
            $((concat!($prefix, stringify!($name)), $name as u32),)+
        ];
    };
}

/// Top-level GPU layout constants emitted into `engine_layout.slang`.
pub const TOP_LEVEL_SLANG: &[(&str, u32)] = &[
    ("VIS_DIRECT_PRIM_BITS", VIS_DIRECT_PRIM_BITS),
    ("VIS_INDEXED_PRIM_BITS", VIS_INDEXED_PRIM_BITS),
    ("GPU_MAX_INSTANCES", GPU_MAX_INSTANCES),
    ("HUD_TILE_SIZE", HUD_TILE_SIZE),
    ("NOISE_TILE_SIDE", NOISE_TILE_SIDE),
    ("NOISE_FRAMES_PER_ROW", NOISE_FRAMES_PER_ROW),
    ("LG_FAR_METRES", LIGHT_GRID_FAR_METRES),
    ("LG_DIM_X", LIGHT_GRID[0]),
    ("LG_DIM_Y", LIGHT_GRID[1]),
    ("LG_DIM_Z", LIGHT_GRID[2]),
    ("LG_STRIDE", LIGHT_CELL_WORDS),
    ("LG_INDEX_BITS", LIGHT_INDEX_BITS),
    ("LG_MAX_LIGHTS", MAX_LIGHTS),
    ("LG_GLOBAL_WORDS", GLOBAL_LIGHT_WORDS),
    ("VSM_LEVELS", layout_word(VSM_PAGE_WIDTHS.len())),
    ("FAR_RECEIVER_SIDE", FAR_RECEIVER_SIDE),
    ("MATERIAL_MODEL_COUNT", layout_word(MATERIAL_MODEL_COUNT)),
    ("MATERIAL_PBR_EXTENDED", layout_word(MATERIAL_PBR_EXTENDED)),
    ("MATERIAL_BIN_COUNT", layout_word(MATERIAL_BIN_COUNT)),
    ("GEOM_ROOT_BANK_PAGES", GEOM_ROOT_BANK_PAGES),
    ("GEOM_STREAM_BANK_PAGES", GEOM_STREAM_BANK_PAGES),
    ("GEOM_MAX_STREAM_PAGES", GEOM_MAX_STREAM_PAGES),
    ("DAG_CELL_WIDTH", DAG_CELL_WIDTH),
    ("DAG_ROW_GROUPS", DAG_ROW_GROUPS),
    ("DAG_TRI_LIMIT", DAG_TRI_LIMIT),
    ("DAG_BRICK_LIMIT", DAG_BRICK_LIMIT),
    ("DAG_FANOUT", DAG_FANOUT),
    ("DAG_MAX_VERTICES", DAG_MAX_VERTICES),
    ("DAG_MAX_TRIANGLES", DAG_MAX_TRIANGLES),
    ("DAG_RANGE_WIDTH", DAG_RANGE_WIDTH),
    ("DAG_BRICK_JOINT_SHIFT", DAG_BRICK_JOINT_SHIFT),
    ("FAR_SHADOW_RES", FAR_SHADOW_RES),
];

/// Every Slang constant table exported by `engine-gpu-abi` in deterministic emission order.
pub const ALL_SLANG_TABLES: &[&[(&str, u32)]] = &[
    TOP_LEVEL_SLANG,
    cluster_args::SLANG,
    feedback::SLANG,
    culling::SLANG,
    camera_flags::SLANG,
    world_light::SLANG,
    world_cache::SLANG,
    radiance_cache::SLANG,
    irradiance_field::SLANG,
    instance_flags::SLANG,
    svt::SLANG,
    rvt::SLANG,
    tess::SLANG,
    lighting_stride::SLANG,
];

/// Non-zero VT feedback words. Asset dimensions and the physical mip entry are checked
/// against these sizes at the point of registration.
pub mod svt {
    shared_constants! {
        "SVT_";
        COORD_BITS: u32 = 7;
        MIP_BITS: u32 = 4;
        SLOT_BITS: u32 = 11;
        MIP_SHIFT: u32 = 2 * COORD_BITS;
        SLOT_SHIFT: u32 = MIP_SHIFT + MIP_BITS;
    }
    const _: () = assert!(SLOT_SHIFT + SLOT_BITS < 32);
}

/// Systematic Runtime Virtual Texture (RVT) GPU constants sharing the unified VT feedback ring.
pub mod rvt {
    use super::svt;

    shared_constants! {
        "RVT_";
        MAX_VOLUMES: u32 = 4;
        FEEDBACK_SLOT_BASE: u32 = (1 << svt::SLOT_BITS) - MAX_VOLUMES;
        MAX_STAMPS: u32 = 256;
        MAX_BAKES_PER_FRAME: u32 = 8;
    }
}

/// UE6-modeled Nanite Tessellation constants (`NaniteDefinitions.h`).
pub mod tess {
    shared_constants! {
        "TESS_";
        TABLE_SIZE: u32 = 14;
        TABLE_PO2_SIZE: u32 = 16;
        TABLE_IMMEDIATE_SIZE: u32 = 8;
        MAX_PATCH_SPLIT_LEVELS: u32 = 6;
        PATCH_SPLIT_ARG_COUNT: u32 = 5;
        BARYCENTRIC_MAX: u32 = 1 << 15;
        MAX_CANDIDATE_PATCHES_P1: u32 = 524_288;
        MAX_CANDIDATE_PATCHES_P2: u32 = 262_144;
        MAX_OCCLUDED_PATCHES: u32 = 262_144;
        MAX_VISIBLE_PATCHES_P1: u32 = 262_144;
        MAX_VISIBLE_PATCHES_P2: u32 = 131_072;
    }
}

/// Byte strides of packed lighting records passed by device address. Host
/// allocation and shader-side sizeof assertions consume this same table.
pub mod lighting_stride {
    use super::draw_flags::{FIELD_IRR_RES, FIELD_RES, PROBE_TRACE_SIDE, RC_RES};

    const FINE: u64 = (RC_RES * RC_RES) as u64;
    const DIRECTIONS: u64 = (PROBE_TRACE_SIDE * PROBE_TRACE_SIDE) as u64;
    shared_constants! {
        "STRIDE_";
        LIGHT_PACKET: u64 = 40;
        VISIBILITY_TILE: u64 = 24;
        DIRECT_SIGNAL: u64 = 12;
        DIRECT_RECORD: u64 = 32;
        SPECULAR_PATH: u64 = 32;
        REFL_PENDING_HIT: u64 = 64;
        PHASE_HISTORY: u64 = 16;
        PROBE: u64 = 48;
        PROBE_SH: u64 = 40;
        DIRECTION_BIN: u64 = 8;
        DIRECTION_TILE: u64 = 16 + DIRECTIONS * DIRECTION_BIN;
        BOUNCE_JOB: u64 = 24;
        GI_PENDING_HIT: u64 = 72;
        GI_SHADE_JOB: u64 = 40;
        WC_SURFACE: u64 = 32;
        WC_LIGHT: u64 = 32;
        WC_VERTEX: u64 = WC_SURFACE + 16;
        WC_SUM: u64 = 48;
        RC_CELL: u64 = 32;
        RC_RAY: u64 = 12;
        RC_PENDING_HIT: u64 = 48;
        RC_SHADE_JOB: u64 = 40;
        RC_PAGE: u64 = FINE * RC_RAY + 4;
        // Resolution mask, offset and validity, ray history, distance
        // moments and irradiance. The one-texel seam is implicit.
        FIELD_PAGE: u64 = 20 + (FIELD_RES * FIELD_RES) as u64 * (RC_RAY + 4)
            + (FIELD_IRR_RES * FIELD_IRR_RES) as u64 * 8;
        FIELD_SAMPLE: u64 = 24;
    }
}

/// Camera frame reset, shadow enable, and hardware ray-query control bits.
pub mod camera_flags {
    shared_constants! {
        "";
        CAMERA_FLAG_RESET_HISTORY: u32 = 1;
        CAMERA_FLAG_SUN_SHADOW: u32 = 1 << 1;
        CAMERA_FLAG_LOCAL_SHADOW: u32 = 1 << 2;
        CAMERA_FLAG_CAMERA_CUT: u32 = 1 << 3;
        CAMERA_FLAG_HARDWARE_TRACE: u32 = 1 << 4;
        CAMERA_FLAG_RESET_DISPLAY: u32 = 1 << 5;
        CAMERA_FLAG_RESET_SKY: u32 = 1 << 6;
        CAMERA_FLAG_STATIC_RAYS: u32 = 1 << 7;
        CAMERA_FLAG_RESET_PROBES: u32 = 1 << 8;
        CAMERA_FLAG_REFLECTION_SSR: u32 = 1 << 9;
    }
}

/// World-space voxel light grid and occluder indexing dimensions.
pub mod world_light {
    shared_constants! {
        "";
        WORLD_LIGHT_XZ: u32 = 48;
        WORLD_LIGHT_Y: u32 = 24;
        WORLD_LIGHT_CELL: u32 = 4;
        WORLD_LIGHT_ANCHORS: u32 = 4;
        WORLD_LIGHT_TAIL: u32 = 12;
        WORLD_LIGHT_STRIDE: u32 = WORLD_LIGHT_ANCHORS + WORLD_LIGHT_TAIL + 1;
        WORLD_LIGHT_REVISIONS: u32 = 3;
    }
}

/// 24-cascade spatial-hash WorldCache and GI trace constants.
pub mod world_cache {
    shared_constants! {
        "";
        WC_SLOT_BITS: u32 = 20;
        WC_PROBE_STEPS: u32 = 4;
        WC_HEADER_BYTES: u32 = 48;
        WC_DEFRAG: u32 = 256;
        WC_TILE: u32 = 8;
        WC_CAPACITY: u32 = 524_288;
        GI_TRACE_METRES: u32 = 200;
        WC_BOUNCES: u32 = 2;
        WC_MAX_AGE: u32 = 64;
        WC_HISTORY: u32 = 16;
    }
}

/// Directional RadianceCache probe atlas & update budget constants.
pub mod radiance_cache {
    // A temporary probe atlas is sized for cold views independently of
    // the steady ray budget. Align its row width to a power of two.
    const fn temporary_probes(pages: u32, budget: u32) -> u32 {
        let count = pages.div_ceil(6);
        let side = count.isqrt();
        let width = side.next_power_of_two();
        let capacity = (side * side).div_ceil(width) * width;
        if capacity > budget { capacity } else { budget }
    }
    shared_constants! {
        "";
        RC_SIDE: u32 = 48;
        RC_LEVELS: u32 = 4;
        RC_RES: u32 = 32;
        RC_BASE_RES: u32 = RC_RES / 2;
        RC_TILE: u32 = 8;
        RC_BUDGET: u32 = 100;
        RC_COST_BUDGET: u32 = RC_BUDGET * 4;
        RC_CONTROL_WORDS: u32 = 48;
        RC_PAGES: u32 = 128 * 128;
        RC_MAX_UPDATES: u32 = temporary_probes(RC_PAGES, RC_COST_BUDGET);
        RC_UNUSED_FRAMES: u32 = 8;
    }
}

/// IrradianceField world probe volume & screen-probe tiling constants.
pub mod irradiance_field {
    shared_constants! {
        "";
        FIELD_SIDE: u32 = 64;
        FIELD_LEVELS: u32 = 6;
        FIELD_RES: u32 = 16;
        FIELD_IRR_RES: u32 = 6;
        FIELD_UNUSED_FRAMES: u32 = 2;
        FIELD_MARK_STRIDE: u32 = 4;
        FIELD_GATHER_STRIDE: u32 = 2;
        PROBE_SPACING: u32 = 16;
        PROBE_TRACE_SIDE: u32 = 8;
        GI_BIN_COUNT: u32 = 4 * 4 * 64;
        DISPATCH_ROW_GROUPS: u32 = 65535;
    }
}

/// Per-mesh and per-instance GPU draw flags and motion-slot sentinels.
pub mod instance_flags {
    shared_constants! {
        "";
        MESH_FLAG_INDEX_U16: u32 = 1;
        MESH_FLAG_BACKFACE_CULLABLE: u32 = 1 << 1;
        INST_FLAG_CAST_SHADOW_NEAR: u32 = 1 << 4;
        INST_FLAG_CAST_SHADOW_FAR: u32 = 1 << 5;
        INST_FLAG_VSM_STATIC_SKIN: u32 = 1 << 6;
        INST_FLAG_MOTION_INVALID: u32 = 1 << 7;
        INST_CANOPY_HEIGHT_SHIFT: u32 = 8;
        PREV_MODEL_NONE: u32 = 0xFFFF;
    }
}

/// Unified re-export of domain-grouped GPU flags for concise wildcard imports.
pub mod draw_flags {
    pub use super::camera_flags::{
        CAMERA_FLAG_CAMERA_CUT, CAMERA_FLAG_HARDWARE_TRACE, CAMERA_FLAG_LOCAL_SHADOW,
        CAMERA_FLAG_REFLECTION_SSR, CAMERA_FLAG_RESET_DISPLAY, CAMERA_FLAG_RESET_HISTORY,
        CAMERA_FLAG_RESET_PROBES, CAMERA_FLAG_RESET_SKY, CAMERA_FLAG_STATIC_RAYS,
        CAMERA_FLAG_SUN_SHADOW,
    };
    pub use super::instance_flags::{
        INST_FLAG_CAST_SHADOW_FAR, INST_FLAG_CAST_SHADOW_NEAR, INST_FLAG_MOTION_INVALID,
        INST_FLAG_VSM_STATIC_SKIN, MESH_FLAG_BACKFACE_CULLABLE, MESH_FLAG_INDEX_U16,
        PREV_MODEL_NONE,
    };
    pub use super::irradiance_field::{
        DISPATCH_ROW_GROUPS, FIELD_GATHER_STRIDE, FIELD_IRR_RES, FIELD_LEVELS, FIELD_MARK_STRIDE,
        FIELD_RES, FIELD_SIDE, FIELD_UNUSED_FRAMES, GI_BIN_COUNT, PROBE_SPACING, PROBE_TRACE_SIDE,
    };
    pub use super::radiance_cache::{
        RC_BASE_RES, RC_BUDGET, RC_CONTROL_WORDS, RC_COST_BUDGET, RC_LEVELS, RC_MAX_UPDATES,
        RC_PAGES, RC_RES, RC_SIDE, RC_TILE, RC_UNUSED_FRAMES,
    };
    pub use super::world_cache::{
        GI_TRACE_METRES, WC_BOUNCES, WC_CAPACITY, WC_DEFRAG, WC_HEADER_BYTES, WC_HISTORY,
        WC_MAX_AGE, WC_PROBE_STEPS, WC_SLOT_BITS, WC_TILE,
    };
    pub use super::world_light::{
        WORLD_LIGHT_ANCHORS, WORLD_LIGHT_CELL, WORLD_LIGHT_REVISIONS, WORLD_LIGHT_STRIDE,
        WORLD_LIGHT_TAIL, WORLD_LIGHT_XZ, WORLD_LIGHT_Y,
    };
}

pub mod culling {
    shared_constants! {
        "DAG_CULL_";
        HIERARCHY: u32 = 1;
        INSTANCE_HIZ: u32 = 1 << 1;
        NODE_HIZ: u32 = 1 << 2;
        CLUSTER_HIZ: u32 = 1 << 3;
        CLUSTER_SAMPLES: u32 = 1 << 4;
    }
}

/// Indirect records contain three dispatch dimensions followed by the work count.
/// Retain each level until readback, independently of the two node buffers.
pub mod cluster_args {
    pub const BVH_LEVELS: usize = 8;
    pub const BVH_MAIN: [u32; BVH_LEVELS] = [0, 4, 8, 12, 104, 108, 132, 136];
    pub const BVH_RECOVERY: [u32; BVH_LEVELS] = [112, 120, 124, 144, 148, 152, 156, 160];
    // The last split dispatch still writes a terminal record at level + 1.
    const SPLIT_WORDS: u32 =
        (super::tess::MAX_PATCH_SPLIT_LEVELS + 1) * super::tess::PATCH_SPLIT_ARG_COUNT;

    shared_constants! {
        "CARGS_";
        BVH_MAIN_BASE: u32 = BVH_MAIN[0];
        BVH_RECOVERY_BASE: u32 = BVH_RECOVERY[0];
        CAND_PASS1: u32 = 16;
        CAND_PASS2: u32 = 20;
        HW_TRI_PASS1: u32 = 24;
        HW_TRI_PASS2: u32 = 28;
        HW_BRICK_PASS1: u32 = 32;
        HW_BRICK_PASS2: u32 = 36;
        SHADOW_NEAR_TRI: u32 = 40;
        SHADOW_FAR_TRI: u32 = 44;

        STAT_BVH_NODES_VISITED: usize = 48;
        STAT_GROUPS_SELECTED: usize = 49;
        STAT_TRI_CLUSTERS_P1: usize = 50;
        STAT_CLUSTERS_HIZ_CULLED: usize = 51;
        STAT_CLUSTERS_RECOVERED: usize = 52;
        STAT_HW_BRICKS: usize = 53;
        STAT_MAIN_TRIS: usize = 54;
        STAT_SHADOW_TRIS: usize = 55;
        STAT_SHADOW_NEAR_CLUSTERS: usize = 56;
        STAT_SHADOW_FAR_CLUSTERS: usize = 57;
        STAT_SW_BRICKS: usize = 58;
        STAT_SHADOW_BRICKS: usize = 59;
        STAT_SHADED_PIXELS: usize = 60;
        STAT_SW_BRICK_EARLY_Z_REJ: usize = 61;
        STAT_SW_BRICK_TRACED_PX: usize = 62;
        STAT_VOXEL_CLUSTERS: usize = 63;

        SW_BRICK_PASS1: u32 = 64;
        SW_BRICK_PASS2: u32 = 68;
        SHADOW_FAR_BRICK: u32 = 72;
        STAT_MAT_BIN_PIXELS_BASE: usize = 76;
        HW_BRICK_SCATTER_P1: u32 = 84;
        HW_BRICK_SCATTER_P2: u32 = 88;
        STAT_ROOT_EARLY_TERM_CLUSTERS: usize = 83;

        SW_TRI_PASS1: u32 = 92;
        SW_TRI_PASS2: u32 = 96;
        STAT_SW_TRI_CLUSTERS: usize = 100;
        STAT_HW_DEMAND_P1: usize = 101;
        STAT_HW_DEMAND_P2: usize = 102;

        STAT_BVH_HIZ_CULLED: usize = 116;

        SHADOW_NEAR_BRICK: u32 = 128;
        SHADOW_RETRY: u32 = 140;

        STAT_CELL_REJECT: usize = 164;
        STAT_INSTANCE_DEFER: usize = 165;
        STAT_INSTANCE_RECOVER: usize = 166;
        STAT_SIMPLE_NODES: usize = 167;
        STAT_COMPLEX_NODES: usize = 168;
        STAT_DOUBLE_GROUPS: usize = 169;
        STAT_RANGE_CLUSTERS: usize = 170;
        STAT_QUEUE_OVERFLOW: usize = 171;
        STAT_STREAM_REQUESTS: usize = 172;
        STAT_SHADOW_SHARED: usize = 173;
        STAT_CELL_HIZ: usize = 174;
        STAT_SHADOW_SPILL: usize = 175;
        DAG_SHADOW_NODES: u32 = STAT_SHADOW_SPILL as u32 + 1;
        DAG_SHADOW_RANGES: u32 = DAG_SHADOW_NODES + 4 * BVH_LEVELS as u32;
        HW_COVERAGE_PASS1: u32 = DAG_SHADOW_RANGES + 4;
        HW_COVERAGE_PASS2: u32 = HW_COVERAGE_PASS1 + 4;
        HW_TWOSIDED_PASS1: u32 = HW_COVERAGE_PASS2 + 4;
        HW_TWOSIDED_PASS2: u32 = HW_TWOSIDED_PASS1 + 4;
        // UE6 Nanite Tessellation indirect queues, 6-level recursive PatchSplit args, and stats.
        TESS_CLUSTER_PASS1: u32 = HW_TWOSIDED_PASS2 + 4;
        TESS_CLUSTER_PASS2: u32 = TESS_CLUSTER_PASS1 + 4;
        TESS_VISIBLE_PATCHES_P1: u32 = TESS_CLUSTER_PASS2 + 4;
        TESS_VISIBLE_PATCHES_P2: u32 = TESS_VISIBLE_PATCHES_P1 + 4;
        TESS_SPLIT_ARGS_P1: u32 = TESS_VISIBLE_PATCHES_P2 + 4;
        TESS_SPLIT_ARGS_P2: u32 = TESS_SPLIT_ARGS_P1 + SPLIT_WORDS;
        TESS_QUEUE_STATE: u32 = TESS_SPLIT_ARGS_P2 + SPLIT_WORDS;
        STAT_TESS_CLUSTERS: usize = (TESS_QUEUE_STATE + 4) as usize;
        STAT_TESS_IMMEDIATE_TRIS: usize = STAT_TESS_CLUSTERS + 1;
        STAT_TESS_SPLIT_PATCHES: usize = STAT_TESS_IMMEDIATE_TRIS + 1;
        STAT_TESS_VISIBLE_PATCHES: usize = STAT_TESS_SPLIT_PATCHES + 1;
        STAT_TESS_PATCH_TRIS: usize = STAT_TESS_VISIBLE_PATCHES + 1;
        STAT_TESS_OCCLUDED_PATCHES: usize = STAT_TESS_PATCH_TRIS + 1;
    }

    pub const WORD_COUNT: usize = STAT_TESS_OCCLUDED_PATCHES + 1;
    pub const BYTE_COUNT: usize = WORD_COUNT * size_of::<u32>();
    const _: () = assert!(BYTE_COUNT == 1296);
    const _: () = assert!(
        STAT_MAT_BIN_PIXELS_BASE + super::MATERIAL_BIN_COUNT <= STAT_ROOT_EARLY_TERM_CLUSTERS
    );
}

/// Feedback stays in a separate buffer from indirect commands. The first
/// shadow demand is retained even when the final dispatch needs a retry.
pub mod feedback {
    shared_constants! {
        "FB_";
        FRUSTUM_VISIBLE: usize = 0;
        HIZ_DEFERRED: usize = 1;
        HIZ_RECOVERED: usize = 2;
        INDEXED_TRIS: usize = 3;
        CACHE_MERGED: usize = 4;
        GI_DISOCCLUDED: usize = 5;
        VSM_REQUESTED: usize = 6;
        VSM_CACHE_HITS: usize = 7;
        VSM_DIRTY: usize = 8;
        VSM_ADMITTED: usize = 9;
        SHADOW_DEMAND: usize = 10;
        SHADOW_RETRY: usize = 14;
        SHADOW_BRICK_LIMIT: usize = 15;
        SHADOW_TRI_LIMIT: usize = 16;
        SHADOW_DROPPED: usize = 17;
        NEAR_TRIS: usize = 18;
        FAR_TRIS: usize = 19;
        NEAR_BRICKS: usize = 20;
        FAR_BRICKS: usize = 21;
        GI_PRIMARY: usize = 22;
        GI_EDGE: usize = 23;
        GI_REUSE: usize = 24;
        CACHE_OFFERS: usize = 25;
        CACHE_STORED: usize = 26;
        CACHE_REFLECTED: usize = 27;
        LIGHT_TILES: usize = 28;
        LIGHT_CANDIDATES: usize = 29;
        LIGHT_FILTERED: usize = 30;
        LIGHT_STOCHASTIC: usize = 31;
        WC_QUERIES: usize = 32;
        WC_HITS: usize = 33;
        WC_PARENT: usize = 34;
        WC_REJECTED: usize = 35;
        WC_PROBES: usize = 36;
        WC_COLLISIONS: usize = 37;
        WC_FULL: usize = 38;
        WC_NO_DATA: usize = 39;
        WC_NEW: usize = 40;
        WC_EXPIRED: usize = 41;
        WC_ACTIVE: usize = 42;
        GI_SCREEN: usize = 43;
        GI_SURFACE: usize = 44;
        GI_SHADED: usize = 45;
        GI_ENVIRONMENT: usize = 46;
        GI_RAYS: usize = 47;
        GI_DEMAND: usize = 48;
        GI_PIXELS: usize = 49;
        GI_GAPS: usize = 50;
        RC_MARKED: usize = 51;
        RC_READY: usize = 52;
        RC_TRACED: usize = 53;
        RC_NEW: usize = 54;
        RC_SCREEN: usize = 55;
        RC_WORLD: usize = 56;
        RC_SKY: usize = 57;
        GI_RADIANCE: usize = 58;
        RC_REFLECTED: usize = 59;
        MEGA_GUIDED: usize = 60;
        MEGA_VISIBLE: usize = 61;
        MEGA_HIDDEN: usize = 62;
        MEGA_MERGED: usize = 63;
        GI_SPLIT: usize = 64;
        GI_LIT_HISTORY: usize = 65;
        GI_LIT_FAR: usize = 66;
        GI_BIN_QUARTERS: usize = 67;
        GI_BIN_MOVING: usize = 68;
        GI_BIN_ACTIVE: usize = 69;
        RC_COARSE: usize = 70;
        RC_REFINED: usize = 71;
        RC_PAGE_STALL: usize = 72;
        RC_OCCUPIED: usize = 73;
        GI_SURFACE_RESCUE: usize = 74;
        GI_HISTORY_RESCUE: usize = 75;
        MEGA_CELLS: usize = 76;
        MEGA_QUERIES: usize = 77;
        MEGA_UNSUPPORTED: usize = 78;
        MEGA_SUPPORTED: usize = 79;
        DIRECT_VALID: usize = 80;
        DIRECT_REUSE: usize = 81;
        DIRECT_BICUBIC: usize = 82;
        DIRECT_RECOVERED: usize = 83;
        GI_PIXEL_VALID: usize = 84;
        GI_PIXEL_REUSE: usize = 85;
        GI_PIXEL_MOVING: usize = 86;
        GI_PIXEL_LIMITED: usize = 87;
        // The reflection reservoir writes four consecutive counters.
        RESAMPLE_REFLECTION: usize = 88;
        GI_SCREEN_FIRST: usize = 92;
        GI_HW_FIRST: usize = 93;
        GI_HW_RESUME: usize = 94;
        GI_HW_REPROJECT: usize = 95;
        GI_BOUNCES: usize = 96;
        GI_HW_BOUNCE: usize = 97;
        WC_SCREEN_FIRST: usize = 98;
        WC_HW_RAYS: usize = 99;
        GI_LIT_MIXED: usize = 100;
        GI_REDUNDANT: usize = 101;
        GI_NO_SLOT: usize = 102;
        GI_DUAL_TILE: usize = 103;
        HIT_RECEIVERS: usize = 104;
        HIT_CANDIDATES: usize = 105;
        HIT_OVERFLOW: usize = 106;
        HIT_ELIGIBLE: usize = 107;
        HIT_SELECTED: usize = 108;
        FIELD_MARKED: usize = 109;
        FIELD_READY: usize = 110;
        FIELD_TRACED: usize = 111;
        FIELD_NEW: usize = 112;
        FIELD_SCREEN: usize = 113;
        FIELD_WORLD: usize = 114;
        FIELD_SKY: usize = 115;
        FIELD_COARSE: usize = 116;
        FIELD_REFINED: usize = 117;
        FIELD_PAGE_STALL: usize = 118;
        FIELD_OCCUPIED: usize = 119;
        FIELD_RELOCATED: usize = 120;
        FIELD_INVALID: usize = 121;
        FIELD_PIXELS: usize = 122;
        FIELD_MISSING: usize = 123;
        MEGA_SCREEN_BLOCKED: usize = 124;
        MEGA_SCREEN_CLEAR: usize = 125;
        MEGA_HW: usize = 126;
        MEGA_CONTACT: usize = 127;
        // Optional geometry and material audit variants only.
        AUDIT_SW_TRIS: usize = 128;
        AUDIT_SW_BOX: usize = 129;
        AUDIT_SW_COVERED: usize = 130;
        AUDIT_SW_LOST: usize = 131;
        AUDIT_HW_MASK: usize = 132;
        AUDIT_HW_MASK_REJECT: usize = 133;
        AUDIT_HW_COVERED: usize = 134;
        AUDIT_HW_LOST: usize = 135;
        AUDIT_BASE_SCALE: usize = 136;
        AUDIT_VM_PIXELS: usize = 137;
        AUDIT_VM_OPS: usize = 138;
        AUDIT_VM_MAPS: usize = 139;
        AUDIT_VM_WAVES: usize = 140;
        AUDIT_VM_PROGRAMS: usize = 141;
    }
    pub const WORD_COUNT: usize = AUDIT_VM_PROGRAMS + 1;
    // Check every exported slot, including counters between the group boundaries
    // below. Only demand and reflection occupy four words in the packed packet.
    const _: () = {
        let mut index = 0;
        let mut next = 0;
        while index < SLANG.len() {
            let word = SLANG[index].1 as usize;
            assert!(word == next, "overlap or gap in feedback packet");
            next += match word {
                SHADOW_DEMAND | RESAMPLE_REFLECTION => 4,
                _ => 1,
            };
            index += 1;
        }
        assert!(next == WORD_COUNT);
    };
    const _: () = assert!(
        RESAMPLE_REFLECTION + 4 == GI_SCREEN_FIRST
            && GI_SCREEN_FIRST + 8 == GI_LIT_MIXED
            && GI_REDUNDANT + 3 == HIT_RECEIVERS
            && HIT_RECEIVERS + 5 == FIELD_MARKED
            && FIELD_MARKED + 7 == FIELD_COARSE
            && FIELD_COARSE + 8 == MEGA_SCREEN_BLOCKED
            && MEGA_SCREEN_BLOCKED + 4 == AUDIT_SW_TRIS
            && AUDIT_SW_TRIS + 14 == WORD_COUNT
    );
}
