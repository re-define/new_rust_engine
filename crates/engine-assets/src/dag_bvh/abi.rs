//! GPU C-ABI structures and intermediate baked DAG payload types shared between offline
//! baking (`dag_bvh`), paging (`dag_paging`), and Slang cluster/voxel traversal shaders.

use bytemuck::{Pod, Zeroable};

pub const MAX_CLUSTER_BONE_INFLUENCES: usize = 12;
pub const MAX_BRICKS_PER_VOXEL_CLUSTER: usize = 16;
pub const MESHLET_FLAG_VOXEL_BRICKS: u32 = 1 << 0;

/// 64-byte (exact 1× L2 cache line) GPU 8-way BVH Node (`shaders/core/common.slang::GpuBvhNode`)
/// with exact local AABB + 32-bit `bone_mask` for official UE `SkinClusterBounds` node culling!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuBvhNode {
    pub lod_sphere: [f32; 4],
    pub box_center: [f32; 3],
    pub max_error: f32,
    pub box_extent: [f32; 3],
    /// Bitmask of skeletal bone indices (`0..31`) influencing descendants (0 = unskinned or >31 bones).
    pub bone_mask: u32,
    pub first_child_or_group: u32,
    /// Low 16 bits: `child_count` (`0..=8`), High 16 bits: BVH `level`.
    pub child_count_and_level: u32,
    /// Each byte stores lane starts, valid lanes, expanded children and interior children.
    pub frontier: u32,
    /// Precomputed `length(box_extent)` paired with `box_center` to form exact `bounds_sphere`.
    pub sphere_radius: f32,
}
const _: () = assert!(std::mem::size_of::<GpuBvhNode>() == 64);

impl GpuBvhNode {
    #[inline]
    pub const fn pack_child_count_and_level(child_count: u32, level: u32) -> u32 {
        (child_count & 0xFFFF) | ((level & 0xFFFF) << 16)
    }

    #[inline]
    pub const fn child_count(self) -> u32 {
        self.child_count_and_level & 0xFFFF
    }

    #[inline]
    pub const fn level(self) -> u32 {
        self.child_count_and_level >> 16
    }

    #[inline]
    pub const fn bounds_sphere(self) -> [f32; 4] {
        [
            self.box_center[0],
            self.box_center[1],
            self.box_center[2],
            self.sphere_radius,
        ]
    }
}

/// Slim 32-byte GPU Nanite Cluster DAG Group (`shaders/core/common.slang::GpuClusterGroup`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuClusterGroup {
    pub bounds_sphere: [f32; 4],
    pub geometric_error: f32,
    pub parent_error: f32,
    pub first_cluster: u32,
    pub cluster_count: u32,
}
const _: () = assert!(std::mem::size_of::<GpuClusterGroup>() == 32);

/// Intermediate unpaged CPU cluster descriptor produced by `bake_mesh_dag_bvh` before
/// `dag_paging::pack_dag_into_pages` compacts page-local offsets into 64-byte `GpuMeshlet`.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct BakedMeshlet {
    pub bounds_sphere: [f32; 4],
    pub lod_sphere: [f32; 4],
    pub box_center: [f32; 3],
    pub cluster_error: f32,
    pub box_extent: [f32; 3],
    pub parent_error: f32,
    /// Triangle mode: offset in `meshlet_vertices[]` | Voxel mode: offset in `voxel_bricks[]`.
    pub vertex_offset: u32,
    /// Triangle mode: unique vertex count (`1..=MAX_MESHLET_VERTS`) | Voxel mode: brick count (`1..=16`).
    pub vertex_count: u32,
    /// Triangle mode: offset in `meshlet_triangles[]` | Voxel mode: base cell offset.
    pub triangle_offset: u32,
    /// Triangle mode: triangle count (`1..=MAX_MESHLET_TRIS`) | Voxel mode: total occupied voxel cells.
    pub triangle_count: u32,
    pub group_idx: u32,
    pub flags: u32,
    /// Offset into `cluster_bone_influences[]` (`packed = (bone_idx << 8) | weight_u8`).
    pub bone_influence_offset: u32,
    /// Number of influencing bones for GPU `SkinClusterBounds` & `SampleVoxelPerClusterSkinningTransform`.
    pub bone_influence_count: u32,
}

/// 64-byte (exact 1× L2 cache line) GPU Unified Nanite Cluster (`shaders/core/common.slang::GpuMeshlet`) —
/// represents EITHER a Triangle Meshlet (`flags & MESHLET_FLAG_VOXEL_BRICKS == 0`) OR a Voxel Brick
/// Cluster (`flags & MESHLET_FLAG_VOXEL_BRICKS != 0`) inside a 64 KiB Root / 128 KiB Streaming page!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuMeshlet {
    pub lod_sphere: [f32; 4],
    pub box_center: [f32; 3],
    pub cluster_error: f32,
    pub box_extent: [f32; 3],
    /// Exact tight bounding-sphere radius paired with `box_center` (`bounds_sphere = float4(box_center, sphere_radius)`).
    pub sphere_radius: f32,
    /// `[0..16]` page-local `vertex_offset` / `brick_offset` (`u16`),
    /// `[16..24]` `vertex_count` / `brick_count` (`u8`, `<= 128`),
    /// `[24..32]` `bone_influence_count` (`u8`, `<= 12`).
    pub vertex_off_and_cnt: u32,
    /// `[0..16]` page-local `triangle_offset` / `cell_base` (`u16`),
    /// `[16..32]` `triangle_count` / `cell_count` (`u16`).
    pub tri_off_and_cnt: u32,
    /// `[0..16]` page-local `bone_influence_offset` (`u16`),
    /// `[16]` `root_cut` bit (`1` iff `parent_error >= 1e15`), `[17..32]` reserved.
    pub bone_off_and_meta: u32,
    pub flags: u32,
}
const _: () = assert!(std::mem::size_of::<GpuMeshlet>() == 64);

impl GpuMeshlet {
    #[inline]
    pub const fn pack_vertex_off_and_cnt(
        vertex_offset: u32,
        vertex_count: u32,
        bone_influence_count: u32,
    ) -> u32 {
        debug_assert!(vertex_offset <= 0xFFFF);
        debug_assert!(vertex_count <= 0xFF);
        debug_assert!(bone_influence_count <= 0xFF);
        (vertex_offset & 0xFFFF)
            | ((vertex_count & 0xFF) << 16)
            | ((bone_influence_count & 0xFF) << 24)
    }

    #[inline]
    pub const fn pack_tri_off_and_cnt(triangle_offset: u32, triangle_count: u32) -> u32 {
        debug_assert!(triangle_offset <= 0xFFFF);
        debug_assert!(triangle_count <= 0xFFFF);
        (triangle_offset & 0xFFFF) | ((triangle_count & 0xFFFF) << 16)
    }

    #[inline]
    pub const fn pack_bone_off_and_meta(bone_influence_offset: u32, is_root_cut: bool) -> u32 {
        debug_assert!(bone_influence_offset <= 0xFFFF);
        (bone_influence_offset & 0xFFFF) | ((is_root_cut as u32) << 16)
    }

    #[inline]
    pub const fn vertex_offset(self) -> u32 {
        self.vertex_off_and_cnt & 0xFFFF
    }

    #[inline]
    pub const fn vertex_count(self) -> u32 {
        (self.vertex_off_and_cnt >> 16) & 0xFF
    }

    #[inline]
    pub const fn bone_influence_count(self) -> u32 {
        self.vertex_off_and_cnt >> 24
    }

    #[inline]
    pub const fn triangle_offset(self) -> u32 {
        self.tri_off_and_cnt & 0xFFFF
    }

    #[inline]
    pub const fn triangle_count(self) -> u32 {
        self.tri_off_and_cnt >> 16
    }

    #[inline]
    pub const fn bone_influence_offset(self) -> u32 {
        self.bone_off_and_meta & 0xFFFF
    }

    #[inline]
    pub const fn is_root_cut(self) -> bool {
        ((self.bone_off_and_meta >> 16) & 1) != 0
    }
}

/// 32-byte (exact 1/2 L2 cache line) Official UE Sparse `4×4×4` 64-Bit Voxel Brick
/// (`shaders/core/common.slang::GpuVoxelBrick`): stores bit-reversed 64-bit `ReverseBrickBits` for
/// 1-shift DDA hit testing + packed `bounds_packed`, `joint_idx`, and `cell_count`!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVoxelBrick {
    /// `xyz`: tight brick local-space min corner (`BrickMin * VoxelSize`), `w`: `VoxelSize` (m).
    pub origin_size: [f32; 4],
    /// Low 32 bits of `occ.reverse_bits()` (`ReverseBrickBits.x` -> `int64(rev64 << idx) < 0`!).
    pub rev_occ_lo: u32,
    /// High 32 bits of `occ.reverse_bits()` (`ReverseBrickBits.y`).
    pub rev_occ_hi: u32,
    /// `[0..12]` tight occupied sub-box `lo_x|lo_y<<2|lo_z<<4|hi_x<<6|hi_y<<8|hi_z<<10`,
    /// `[12..20]` dominant skeletal `joint_idx` (`0..255`),
    /// `[20..27]` occupied `cell_count` (`1..=64`).
    pub bounds_and_meta: u32,
    /// Start index in `GpuVoxelCell[]` (ordered by set-bit rank `0..popcount-1`).
    pub cell_offset: u32,
}
const _: () = assert!(std::mem::size_of::<GpuVoxelBrick>() == 32);

impl GpuVoxelBrick {
    #[inline]
    pub const fn pack_bounds_and_meta(bounds_packed: u32, joint_idx: u32, cell_count: u32) -> u32 {
        (bounds_packed & 0xFFF) | ((joint_idx & 0xFF) << 12) | ((cell_count & 0x7F) << 20)
    }

    #[inline]
    pub const fn bounds_packed(self) -> u32 {
        self.bounds_and_meta & 0xFFF
    }

    #[inline]
    pub const fn joint_idx(self) -> u32 {
        (self.bounds_and_meta >> 12) & 0xFF
    }

    #[inline]
    pub const fn cell_count(self) -> u32 {
        (self.bounds_and_meta >> 20) & 0x7F
    }
}

/// 24-byte compact occupied cell record inside a `GpuVoxelBrick` (`shaders/core/common.slang::GpuVoxelCell`).
/// Carries the FULL fitted `TSGGX` Normal Distribution (`AvgNormal` + `ndf_alpha` in `packed_normal`)
/// plus ray coverage, material AO, class and quantized UV.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVoxelCell {
    /// A zero or unmatched tag re-evaluates the live material at a sampled UV.
    pub material: u32,
    /// RGB in square-root space and perceptual roughness, each unorm8.
    pub color_rough: u32,
    /// Linear radiance before display, RGB9E5.
    pub emission: u32,
    /// Palette AO, class, metallic and tangent slope variance (unorm8).
    pub properties: u32,
    /// Bits `0..23`: `snorm8x3` fitted SGGX axis `AvgNormal`, Bits `24..31`: `unorm8` SGGX `ndf_alpha` (`Color.A`)!
    pub packed_normal: u32,
    /// Bits `0..5`: 6-face exposure, `6..13`: `unorm8` coverage, `14..22`: `uv.x` q9, `23..31`: `uv.y` q9.
    pub exposed_mask: u32,
}
const _: () = assert!(std::mem::size_of::<GpuVoxelCell>() == 24);

/// Offline cut decisions, saturated per mesh. No GPU-visible layout change.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct CutStats {
    pub triangles: u16,
    pub voxels: u16,
    pub voxel_rejections: u16,
    pub retained: u16,
}

/// Complete baked Unified Mixed Tri+Voxel Cluster DAG + 8-Way BVH + `TSGGX` Bricks + Bone Influences
/// (intermediate builder output consumed by `dag_paging::pack_dag_into_pages` for `NDAG` v13!).
#[derive(Clone, Debug)]
pub struct BakedClusterDag {
    pub cuts: CutStats,
    pub bvh_nodes: Vec<GpuBvhNode>,
    pub bvh_depth: u32,
    pub groups: Vec<GpuClusterGroup>,
    pub meshlets: Vec<BakedMeshlet>,
    /// Meshlet-local references into the authored stream followed by the
    /// generated parent stream. The source mesh never changes.
    pub meshlet_vertices: Vec<u32>,
    pub generated_vertices: Vec<crate::types::GpuVertex>,
    pub generated_skins: Vec<crate::types::GpuSkinVertex>,
    pub meshlet_triangles: Vec<u32>,
    pub voxel_bricks: Vec<GpuVoxelBrick>,
    pub voxel_cells: Vec<GpuVoxelCell>,
    /// Packed UE `ClusterBoneInfluences` / `VoxelBoneInfluences`: `(bone_idx << 8) | weight_u8`.
    pub cluster_bone_influences: Vec<u32>,
    pub lod_level_count: u32,
    pub root_group_start: u32,
    pub root_group_count: u32,
    pub root_max_error: f32,
    pub voxel_cluster_count: u32,
    pub has_voxel_bricks: bool,
    /// Per-cluster exact child group index (`u32::MAX` for true LOD 0 leaves, else `0..groups.len()`),
    /// establishing the exact DAG parent-cluster <-> child-group dependency graph for `FFixupChunk`!
    pub cluster_child_group: Vec<u32>,
    /// Per-group DAG LOD level (`0` = finest LOD 0, increasing toward root).
    pub group_lod_levels: Vec<u32>,
}
