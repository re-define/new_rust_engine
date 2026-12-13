#include "engine_layout.slang"

static const uint LG_TOTAL_CLUSTERS = LG_DIM_X * LG_DIM_Y * LG_DIM_Z;
static const uint LG_GLOBAL_OFFSET = LG_TOTAL_CLUSTERS * LG_STRIDE;
static const float LG_Z_NEAR = 0.25;
static const float LG_Z_FAR = 650.0;
static const uint VF_D = VF_SIDE * VF_SIDE;
static const float VF_Z_NEAR = 1.0;
static const float VF_Z_FAR = 650.0;

uint lightGridOffset(float2 uv, float view_z) {
    uint2 dims = uint2(LG_DIM_X, LG_DIM_Y);
    uint2 xy = min(uint2(saturate(uv) * float2(dims)), dims - 1u);
    float depth = log(max(view_z, LG_Z_NEAR) / LG_Z_NEAR) / log(LG_Z_FAR / LG_Z_NEAR);
    uint z = min(uint(saturate(depth) * float(LG_DIM_Z)), LG_DIM_Z - 1u);
    return ((z * LG_DIM_Y + xy.y) * LG_DIM_X + xy.x) * LG_STRIDE;
}

// Shared Bindless + BDA ABI across all modular render passes.
// Official UE 5.7+ Nanite ABI:
// - Dual Current + Previous Frame Nanite Skinning (`skin_offset` / `prev_skin_offset` + `SkinClusterBounds`)
// - Unified Mixed Triangle + Voxel Cluster DAG (`GpuBvhNode`, `GpuClusterGroup`, `GpuMeshlet`, `GpuVoxelBrick`)
// - `ReverseBrickBits` 64-bit DDA + `TSGGX` Normal Distribution (`AvgNormal` + `ndf_alpha`)
// - Logarithmic Depth-Bucketed Front-to-Back Voxel Rasterization (`DEPTH_BUCKET_COUNT = 64`)
// - Per-Pixel Material Shading Binning (`GpuShadingBinMeta` + Morton `decodeMorton2D`)
//
// Descriptor Set 0 (global long-lived BindlessHeap):
//   binding 0: SampledImage2D[]
//   binding 1: StorageImage2D[] (RWTexture2D)
//   binding 2: SamplerState[]   (0=linear_repeat_aniso, 1=nearest_clamp, 2=linear_clamp_aniso_svt, 3=linear_clamp)

[[vk::binding(0, 0)]] Texture2D<float4> gTextures[];
[[vk::binding(1, 0)]] RWTexture2D<float4> gStorageImages[];
[[vk::binding(2, 0)]] SamplerState gSamplers[];

// Slim 24-byte static vertex (`80 B -> 24 B`, 70% VRAM & bandwidth reduction!)
// Skinning attributes (`joints_u8x4`, `weights_u8x4`) live in an optional 8B `GpuSkinVertex` side-stream!
struct VertexData {
    float3 pos;        // 12 B
    uint   oct_normal; // 4 B (`snorm16x2` octahedral encoded unit normal -> 0.003 deg precision!)
    float2 uv;         // 8 B (full f32 UV for zero shimmer on 4K/tiled terrain)
};

// Optional 8-byte skinning side-stream allocated ONLY for skinned meshes (`mesh.skin_verts_bda != 0`)!
struct GpuSkinVertex {
    uint joints_u8x4;  // 4 × u8 bone indices (`0..255`)
    uint weights_u8x4; // 4 × u8 normalized weights (sum == 255)
};

// 40-byte persistent Mesh Table Entry (`mesh_table_buf[4096]` in GpuOnly VRAM)
struct GpuMeshTableEntry {
    uint64_t vertex_bda;
    uint64_t skin_verts_bda;    // 0 if static / unskinned
    uint64_t index_bda;
    uint64_t cluster_asset_bda; // 0 if traditional VS/FS mesh
    uint     mesh_flags;        // bit 0: MESH_FLAG_INDEX_U16, bit 1: MESH_FLAG_VOXEL_DAG
    uint     index_count;
};

// 48-byte dynamic-only previous-frame affine transform (`prev_models_buf`, allocated ONLY for moving entities!)
struct GpuPrevModel {
    float4 row0;
    float4 row1;
    float4 row2;
};

struct GpuCamera {
    float4x4 view;
    float4x4 proj;
    float4x4 view_proj;
    float4x4 inv_view_proj;
    float4x4 prev_view_proj;
    float4x4 shadow_view_proj;
    float4x4 shadow_view_proj_far;
    float4 frustum_planes[6];  // 5 Reverse-Z main camera frustum planes (L,R,B,T,Near) + pad
    float4 camera_world_pos;   // xyz: world pos, w: time_s
    float4 sun_dir_and_hour;   // xyz: toward sky, w: hour (0..24)
    float4 moon_dir_and_wind;  // xyz: toward sky, w: wind_strength
    float4 sky_and_exposure;   // xyz: zenith tint, w: exposure_ev
    uint4 screen_and_counts;   // x: width, y: height, z: light_count, w: frame_index
    float4 jitter_and_flags;   // xy: jitter_ndc, z: taa_blend, w: denoise_mode
    float4 scene_origin_delta;    // xyz: (camera_world_pos - persistent_scene_origin), w: max_bvh_depth
    float4 shadow_cascade_params; // x: near_half_m, y: far_half_m, z: near_err_m, w: far_err_m
    uint64_t mesh_table_bda;          // Persistent `GpuMeshTableEntry[4096]`
    uint64_t prev_models_bda;         // Dynamic-only `GpuPrevModel[]`
    uint64_t svt_page_table_bda;      // Real collision-free mip-pyramid SVT Page Table (`u32[65536]`)
    uint primary_shadow_light_idx;    // Explicit `lights[]` index for primary shadow caster (`0xFFFFFFFF` = none)
    uint camera_flags;                // Camera control bits (`CAMERA_FLAG_*`)
    uint64_t geom_root_pool_bda;      // P2 `GpuOnly` 64 KiB pinned Root Geometry Page Pool
    uint64_t geom_stream_pool_bda;    // P2 `GpuOnly` 128 KiB on-demand Streaming Geometry Page Pool
    uint feedback_mask;
    uint shadow_streaming;
    uint64_t geom_feedback_bda; // header followed by (request key, maximum priority) pairs
    uint64_t geom_page_used_bits_bda; // `uint[GEOM_MAX_STREAM_PAGES / 32]` resident streaming page LRU keep-alive bitmask
    uint64_t assembly_transforms_bda; // Persistent `GpuOnly` `GpuAssemblyPart[]` SSBO (P2-3)
};

static const uint CAMERA_FLAG_RESET_HISTORY = 1u << 0;

// 64-byte data-driven Atmosphere & Volumetric Fog parameter collection (`GpuAtmosphereParams`).
struct GpuAtmosphereParams {
    float4 fog_height_params;        // x: base_density, y: height_density, z: base_height_m, w: height_falloff
    float4 fog_albedo_and_aerial;    // rgb: linear fog scattering albedo, w: 3D aerial perspective weight (0..1)
    float4 mist_band_params;         // x: band_center_y, y: band_half_height, z: dist_fade_start, w: dist_fade_end
    float4 mist_density_and_globals; // x: mist_density, y: ground_altitude_km, z: enable_fog (>0.5), w: hg_g
};

struct GpuLight {
    float4 pos_and_range;      // xyz: camera-relative pos, w: range
    float4 dir_and_type;       // xyz: normalized aim dir, w: encoded type (0..6)
    float4 color_and_power;    // rgb: linear color, w: intensity
    float4 shape_params;       // x: radius/width, y: height/cos_inner, z: cos_outer/sky_frac, w: flags (bit 0 two_sided/cookie, bit 1 casts shadows)
};

static const uint MAT_FLAG_DOUBLE_SIDED     = 1u << 0;
static const uint MAT_FLAG_TOP_COAT         = 1u << 1;
static const uint MAT_FLAG_VERTEX_PALETTE   = 1u << 2;
static const uint MAT_FLAG_TRIPLANAR_LAYERS = 1u << 3;
static const uint MAT_FLAG_UV_LUT           = 1u << 4;

// 112-byte scene-agnostic GPU Material record matching `GpuMaterial` in `snapshot.rs`.
struct GpuMaterial {
    float4 base_color;         // rgba
    float4 pbr_params;         // x: metallic, y: roughness, z: alpha_cutoff, w: shading_model
    float4 emissive_and_coat;  // rgb: direct linear HDR emissive radiance, w: top-coat strength scale
    uint4 tex_slots;           // x: albedo, y: uv_lut, z: normal_gl, w: orm (R=AO, G=Rough, B=Met)
    uint4 extra_slots;         // x: detail_a, y: detail_b, z: detail_c, w: MAT_FLAG_* bitmask
    float4 custom_vec0;        // Foliage(VERTEX_PALETTE): rgb=secondary_color, w=tip_blend | Water: rgb=foam_color, w=foam_strength
    float4 custom_vec1;        // Foliage(VERTEX_PALETTE): rgb=tip_color, w=variation       | Water: x=wave_speed, y=world_wave_amp, z=uv_flow_speed, w=uv_disp_amp
};

// 80-byte persistent `GpuOnly` Nanite Assembly Part transform record (`AssemblyTransforms` SSBO),
// shared ONCE per unique `NaniteAssemblyAsset` across all GPU instances referencing it!
struct GpuAssemblyPart {
    float4 local_row0;
    float4 local_row1;
    float4 local_row2;
    uint   part_mesh_idx;
    uint   part_material_idx;
    uint   parent_bone_idx;    // `0xFFFFFFFF` = rigid, or `0..skin_count-1` for dual-frame skeletal socket
    uint   tint_packed;        // `unorm8x4` per-placement tint (multiplied with parent `instTint`)
    float4 part_bounds_sphere; // part-local bounding sphere (xyz center, w radius)
};

static const uint ASSEMBLY_PART_NONE = 0xFFFFFFFFu;

// 112-byte persistent `GpuOnly` GPUScene Instance with native zero-flattening Nanite Assembly slice!
// Updated sparsely via `gpu_scene_scatter.slang`!
struct GpuDrawInstance {
    float4 model_row0;       // xyz + tx relative to LWC `scene_origin`
    float4 model_row1;       // xyz + ty relative to LWC `scene_origin`
    float4 model_row2;       // xyz + tz relative to LWC `scene_origin`
    float4 bounds_sphere;    // xyz relative to LWC `scene_origin`, w: world bounding radius
    uint   tint_packed;      // unorm8x4 linear RGBA tint
    uint   mesh_idx;         // index into `cam.mesh_table_bda`
    uint   material_idx;     // index into persistent `material_table_buf`
    uint   prev_model_idx;   // index into `cam.prev_models_bda` (`0xFFFFFFFF` = static!)
    uint   skin_offset;      // Current-frame bone base in `skins_buf` (`0xFFFFFFFF` = unskinned)
    uint   prev_skin_offset; // Previous-frame bone base in `skins_buf`
    uint   flags_and_skin;   // bits 0..15: flags, 16..23: skin_count, bit 24: CLUSTER_LOD
    uint   batch_and_base;   // bits 0..11: batch_idx (0..4095), bits 12..31: batch_base_instance (0..1M)
    uint   assembly_transform_offset; // Start index in persistent `AssemblyTransforms` SSBO
    uint   assembly_transform_count;  // Number of `GpuAssemblyPart` records (`0` = regular mesh!)
    uint   motion_key;
    uint   motion_invalid;
};

// 128-byte (2 cache lines!) dirty patch record consumed by `gpu_scene_scatter.slang`
struct GpuInstancePatch {
    uint dst_slot;
    uint _p0;
    uint _p1;
    uint _p2;
    GpuDrawInstance inst;
};

static const uint INST_FLAG_FOLIAGE          = 1u << 0;
static const uint INST_FLAG_WATER            = 1u << 1;
static const uint INST_FLAG_HLOD_PROXY       = 1u << 3;
static const uint INST_FLAG_CAST_SHADOW_NEAR = 1u << 4;
static const uint INST_FLAG_CAST_SHADOW_FAR  = 1u << 5;
static const uint INST_FLAG_VSM_STATIC_SKIN  = 1u << 6;
static const uint INST_FLAG_CLUSTER_LOD      = 1u << 24;
static const uint MESH_FLAG_INDEX_U16        = 1u << 0;
static const uint MESH_FLAG_VOXEL_DAG        = 1u << 1;

// Shared `cluster_args_buf` (`uint[144]`, 576B) word offsets matching `snapshot.rs::cluster_args`!
static const uint CARGS_BVH_PING_A              = 0u;
static const uint CARGS_BVH_PING_B              = 4u;
static const uint CARGS_BVH_PASS2_A             = 8u;
static const uint CARGS_BVH_PASS2_B             = 12u;
static const uint CARGS_CAND_PASS1              = 16u;
static const uint CARGS_CAND_PASS2              = 20u;
static const uint CARGS_HW_TRI_PASS1            = 24u;
static const uint CARGS_HW_TRI_PASS2            = 28u;
static const uint CARGS_HW_BRICK_PASS1          = 32u;
static const uint CARGS_HW_BRICK_PASS2          = 36u;
static const uint CARGS_SHADOW_NEAR_TRI         = 40u;
static const uint CARGS_SHADOW_FAR_TRI          = 44u;
static const uint CARGS_STAT_BVH_NODES_VISITED  = 48u;
static const uint CARGS_STAT_GROUPS_SELECTED    = 49u;
static const uint CARGS_STAT_TRI_CLUSTERS_P1    = 50u;
static const uint CARGS_STAT_CLUSTERS_HIZ_CULLED= 51u;
static const uint CARGS_STAT_CLUSTERS_RECOVERED = 52u;
static const uint CARGS_STAT_HW_BRICKS          = 53u;
static const uint CARGS_STAT_MAIN_TRIS          = 54u;
static const uint CARGS_STAT_SHADOW_TRIS        = 55u;
static const uint CARGS_STAT_SHADOW_NEAR_CL     = 56u;
static const uint CARGS_STAT_SHADOW_FAR_CL      = 57u;
static const uint CARGS_STAT_SW_BRICKS          = 58u;
static const uint CARGS_STAT_SHADOW_BRICKS      = 59u;
static const uint CARGS_STAT_SHADED_PIXELS      = 60u;
static const uint CARGS_STAT_SW_BRICK_EARLY_Z   = 61u;
static const uint CARGS_STAT_SW_BRICK_TRACED_PX = 62u;
static const uint CARGS_STAT_VOXEL_CLUSTERS     = 63u;
static const uint CARGS_SW_BRICK_PASS1          = 64u;
static const uint CARGS_SW_BRICK_PASS2          = 68u;
static const uint CARGS_SHADOW_FAR_BRICK        = 72u;
static const uint CARGS_HW_BRICK_SCATTER_P1     = 82u;
static const uint CARGS_HW_BRICK_SCATTER_P2     = 86u;
static const uint CARGS_STAT_ROOT_EARLY_TERM_CL = 90u;
static const uint CARGS_SW_TRI_PASS1            = 92u;
static const uint CARGS_SW_TRI_PASS2            = 96u;
static const uint CARGS_STAT_SW_TRI_CLUSTERS    = 100u;
static const uint CARGS_BVH_DEFERRED            = 112u;
static const uint CARGS_STAT_BVH_HIZ_CULLED     = 116u;
static const uint CARGS_SHADOW_NEAR_BRICK       = 128u;

uint instFlags(GpuDrawInstance inst)        { return inst.flags_and_skin & 0xFFFFu; }
uint instSkinCount(GpuDrawInstance inst)    { return (inst.flags_and_skin >> 16u) & 0xFFu; }
uint previousSkinOffset(GpuDrawInstance inst) {
    return inst.prev_skin_offset != 0xFFFFFFFFu ? inst.prev_skin_offset : inst.skin_offset;
}
bool hasSkinPalette(GpuDrawInstance inst, uint64_t matrices) {
    return inst.skin_offset != 0xFFFFFFFFu && matrices != 0 && instSkinCount(inst) > 0u;
}
bool instIsClusterLod(GpuDrawInstance inst) { return (inst.flags_and_skin & INST_FLAG_CLUSTER_LOD) != 0u; }
uint instBatchIdx(GpuDrawInstance inst)     { return inst.batch_and_base & 0xFFFu; }

// Streaming-invariant per-instance seed derived from scene-relative world position (1cm grid) + mesh_idx:
// immune to `inst_idx` shifts when distant World Partition chunks stream in or out!
uint instStableSeed(GpuDrawInstance inst) {
    int3 q = int3(round(float3(inst.model_row0.w, inst.model_row1.w, inst.model_row2.w) * 100.0));
    uint h = uint(q.x) * 73856093u ^ uint(q.y) * 19349663u ^ uint(q.z) * 83492791u ^ (inst.mesh_idx * 2654435761u);
    h ^= h >> 16u;
    h *= 0x7feb352du;
    return h ^ (h >> 15u);
}
uint instBatchBase(GpuDrawInstance inst)    { return (inst.batch_and_base >> 12u) & 0xFFFFFu; }

float4 unpackColorU8x4(uint packed) {
    return float4(
        float(packed & 0xFFu),
        float((packed >> 8u) & 0xFFu),
        float((packed >> 16u) & 0xFFu),
        float((packed >> 24u) & 0xFFu)
    ) * (1.0 / 255.0);
}

float4 instTint(GpuDrawInstance inst) {
    return unpackColorU8x4(inst.tint_packed);
}

float4x4 assemblyPartMat4(GpuAssemblyPart ap) {
    return float4x4(
        ap.local_row0,
        ap.local_row1,
        ap.local_row2,
        float4(0.0, 0.0, 0.0, 1.0)
    );
}

// UE 5.10 `NaniteAssemblyTransform.ush` Modified Gram-Schmidt orthogonalization:
// eliminates shear introduced by non-uniform parent bone transforms while preserving axis lengths!
float4x4 orthogonalizeMat4(float4x4 m) {
    float3 c0 = float3(m[0][0], m[1][0], m[2][0]);
    float3 c1 = float3(m[0][1], m[1][1], m[2][1]);
    float3 c2 = float3(m[0][2], m[1][2], m[2][2]);
    float l0 = length(c0);
    float l1 = length(c1);
    float l2 = length(c2);
    float3 u0 = (l0 > 1e-6) ? (c0 / l0) : float3(1.0, 0.0, 0.0);
    float3 o1 = c1 - u0 * dot(c1, u0);
    float ol1 = length(o1);
    float3 u1 = (ol1 > 1e-6) ? (o1 / ol1) : float3(0.0, 1.0, 0.0);
    float3 o2 = c2 - u0 * dot(c2, u0) - u1 * dot(c2, u1);
    float ol2 = length(o2);
    float3 u2 = (ol2 > 1e-6) ? (o2 / ol2) : cross(u0, u1);
    float3 r0 = u0 * l0;
    float3 r1 = u1 * l1;
    float3 r2 = u2 * l2;
    return float4x4(
        float4(r0.x, r1.x, r2.x, m[0][3]),
        float4(r0.y, r1.y, r2.y, m[1][3]),
        float4(r0.z, r1.z, r2.z, m[2][3]),
        float4(0.0, 0.0, 0.0, 1.0)
    );
}

// Resolve effective mesh, material, skinned culling/raster model, and unskinned LOD-cut model
// for either a regular single-mesh instance (`part_slot == ASSEMBLY_PART_NONE`) OR a GPU-native
// zero-flattening Nanite Assembly part placement (`part_slot != ASSEMBLY_PART_NONE`)!
void resolveAssemblyEffective(
    GpuCamera cam,
    GpuDrawInstance inst,
    uint64_t skin_mats_bda,
    uint part_slot,
    out GpuMeshTableEntry out_mesh,
    out uint out_mat_idx,
    out float4x4 out_model,
    out float4x4 out_lod_model
) {
    float4x4 base_model = instModelRel(inst, cam);
    if (part_slot == ASSEMBLY_PART_NONE || cam.assembly_transforms_bda == 0) {
        out_mesh = instMesh(inst, cam);
        out_mat_idx = inst.material_idx;
        out_model = base_model;
        out_lod_model = base_model;
        return;
    }
    GpuAssemblyPart ap = ((GpuAssemblyPart*)cam.assembly_transforms_bda)[part_slot];
    out_mesh = ((GpuMeshTableEntry*)cam.mesh_table_bda)[ap.part_mesh_idx];
    out_mat_idx = ap.part_material_idx;
    float4x4 part_local = assemblyPartMat4(ap);
    out_lod_model = mul(base_model, part_local);

    uint skin_cnt = instSkinCount(inst);
    if (ap.parent_bone_idx != 0xFFFFFFFFu && hasSkinPalette(inst, skin_mats_bda)) {
        uint b = min(ap.parent_bone_idx, skin_cnt - 1u);
        float4x4 cur_bone = ((float4x4*)skin_mats_bda)[inst.skin_offset + b];
        out_model = mul(base_model, orthogonalizeMat4(mul(cur_bone, part_local)));
    } else {
        out_model = out_lod_model;
    }
}

// Dual-frame variant for `material_resolve.slang` giving exact TAA velocity on bone-attached parts!
void resolveAssemblyEffectiveDual(
    GpuCamera cam,
    GpuDrawInstance inst,
    uint64_t skin_mats_bda,
    uint part_slot,
    out GpuMeshTableEntry out_mesh,
    out uint out_mat_idx,
    out float4x4 out_model,
    out float4x4 out_prev_model,
    out float4 out_tint
) {
    float4x4 base_model = instModelRel(inst, cam);
    float4x4 base_prev = instPrevModelRel(inst, cam);
    float4 base_tint = instTint(inst);
    if (part_slot == ASSEMBLY_PART_NONE || cam.assembly_transforms_bda == 0) {
        out_mesh = instMesh(inst, cam);
        out_mat_idx = inst.material_idx;
        out_model = base_model;
        out_prev_model = base_prev;
        out_tint = base_tint;
        return;
    }
    GpuAssemblyPart ap = ((GpuAssemblyPart*)cam.assembly_transforms_bda)[part_slot];
    out_mesh = ((GpuMeshTableEntry*)cam.mesh_table_bda)[ap.part_mesh_idx];
    out_mat_idx = ap.part_material_idx;
    out_tint = base_tint * unpackColorU8x4(ap.tint_packed);
    float4x4 part_local = assemblyPartMat4(ap);

    uint skin_cnt = instSkinCount(inst);
    if (ap.parent_bone_idx != 0xFFFFFFFFu && hasSkinPalette(inst, skin_mats_bda)) {
        uint b = min(ap.parent_bone_idx, skin_cnt - 1u);
        float4x4* skins = (float4x4*)skin_mats_bda;
        float4x4 cur_bone = skins[inst.skin_offset + b];
        uint p_off = previousSkinOffset(inst);
        float4x4 prev_bone = skins[p_off + b];
        out_model = mul(base_model, orthogonalizeMat4(mul(cur_bone, part_local)));
        out_prev_model = mul(base_prev, orthogonalizeMat4(mul(prev_bone, part_local)));
    } else {
        out_model = mul(base_model, part_local);
        out_prev_model = mul(base_prev, part_local);
    }
}

GpuMeshTableEntry instMesh(GpuDrawInstance inst, GpuCamera cam) {
    return ((GpuMeshTableEntry*)cam.mesh_table_bda)[inst.mesh_idx];
}

float4x4 instModelRel(GpuDrawInstance inst, GpuCamera cam) {
    return float4x4(
        float4(inst.model_row0.xyz, inst.model_row0.w - cam.scene_origin_delta.x),
        float4(inst.model_row1.xyz, inst.model_row1.w - cam.scene_origin_delta.y),
        float4(inst.model_row2.xyz, inst.model_row2.w - cam.scene_origin_delta.z),
        float4(0.0, 0.0, 0.0, 1.0)
    );
}

float4x4 instPrevModelRel(GpuDrawInstance inst, GpuCamera cam) {
    if (inst.prev_model_idx != 0xFFFFFFFFu && cam.prev_models_bda != 0) {
        GpuPrevModel pm = ((GpuPrevModel*)cam.prev_models_bda)[inst.prev_model_idx];
        return float4x4(pm.row0, pm.row1, pm.row2, float4(0.0, 0.0, 0.0, 1.0));
    }
    return instModelRel(inst, cam);
}

float3 instBoundsCenterRel(GpuDrawInstance inst, GpuCamera cam) {
    return inst.bounds_sphere.xyz - cam.scene_origin_delta.xyz;
}

uint loadMeshIndex(GpuMeshTableEntry mesh, uint idx) {
    if ((mesh.mesh_flags & MESH_FLAG_INDEX_U16) != 0u) {
        uint word = ((uint*)mesh.index_bda)[idx >> 1u];
        return (word >> ((idx & 1u) * 16u)) & 0xFFFFu;
    }
    return ((uint*)mesh.index_bda)[idx];
}

void unpackSkinVertex(uint64_t skin_verts_bda, uint v_idx, out uint4 out_joints, out float4 out_weights) {
    if (skin_verts_bda == 0) {
        out_joints = uint4(0u);
        out_weights = float4(0.0);
        return;
    }
    GpuSkinVertex sv = ((GpuSkinVertex*)skin_verts_bda)[v_idx];
    out_joints = uint4(
        sv.joints_u8x4 & 0xFFu,
        (sv.joints_u8x4 >> 8u) & 0xFFu,
        (sv.joints_u8x4 >> 16u) & 0xFFu,
        (sv.joints_u8x4 >> 24u) & 0xFFu
    );
    out_weights = float4(
        float(sv.weights_u8x4 & 0xFFu),
        float((sv.weights_u8x4 >> 8u) & 0xFFu),
        float((sv.weights_u8x4 >> 16u) & 0xFFu),
        float((sv.weights_u8x4 >> 24u) & 0xFFu)
    ) * (1.0 / 255.0);
}

static const uint SHADING_PBR     = 0u;
static const uint SHADING_TOON    = 1u;
static const uint SHADING_FOLIAGE = 2u;
static const uint SHADING_WATER   = 3u;
static const uint SHADING_EMITTER = 4u;
static const uint SHADING_TERRAIN = 5u;
static const uint MATERIAL_BIN_COUNT = 6u;

static const uint DEPTH_BUCKET_COUNT = 64u;

// =============================================================================
// UE 5.7+ Per-Pixel Material Shading Binning Metadata (`NaniteShadeBinning.usf`)
// =============================================================================
struct GpuShadingBinMeta {
    uint pixel_count;          // Exact active pixel count belonging to this Shading Bin
    uint range_start;          // Exclusive prefix-sum start offset into flat `mat_pixel_list[]`
    uint scatter_cursor;       // Atomic scatter cursor during `material_bin_scatter`
    uint _pad0;
};

// =============================================================================
// UE 5.7 Canonical 64-Bit Visibility Buffer (`UVisBuffer64`) ABI
// High 32 bits: asuint(reverse_z_depth) -> single InterlockedMax = Depth + Vis!
// Low  32 bits: vis_id:
//   kind 0b00: DAG Cluster Meshlet Triangle (pass:1, slot:22 [bit21 = SW micro-tri!], tri:7)
//   kind 0b01: 4×4×4 Voxel Brick Cell HW/SW (pass:1, soft:1, job:19, b:3, bit:6)
//   kind 0b10: Traditional wide primitive  (pass:1, visible slot:13, prim:16)
//   kind 0b11: Traditional direct hit      (GPUScene instance:17, prim:13)
// =============================================================================
static const uint VIS_KIND_DAG_TRI  = 0u;
static const uint VIS_KIND_BRICK    = 1u;
static const uint VIS_KIND_TRAD_TRI = 2u;
static const uint VIS_KIND_DIRECT_TRI = 3u;
static const uint VIS_DAG_SOFT_BIT  = 0x200000u;

uint64_t packVis64(float reverse_z_depth, uint vis_id) {
    return (uint64_t(asuint(reverse_z_depth)) << 32ull) | uint64_t(vis_id);
}

uint packVisDagTri(uint pass_bit, uint cluster_slot, uint tri_idx) {
    return (VIS_KIND_DAG_TRI << 30u)
         | ((pass_bit & 1u) << 29u)
         | ((cluster_slot & 0x3FFFFFu) << 7u)
         | (tri_idx & 0x7Fu);
}

uint packVisBrick(uint pass_bit, uint is_soft, uint job_slot, uint b_idx, uint cell_bit) {
    return (VIS_KIND_BRICK << 30u)
         | ((pass_bit & 1u) << 29u)
         | ((is_soft & 1u) << 28u)
         | ((job_slot & 0x7FFFFu) << 9u)
         | ((b_idx & 7u) << 6u)
         | (cell_bit & 63u);
}

uint packVisTradTri(uint pass_bit, uint trad_vis_slot, uint inst_idx, uint prim_id) {
    // Small primitives bypass the per-pass visible list even in very large crowds.
    if (prim_id < (1u << VIS_DIRECT_PRIM_BITS)) {
        return (VIS_KIND_DIRECT_TRI << 30u) | (inst_idx << VIS_DIRECT_PRIM_BITS) | prim_id;
    }
    // CPU batches meshes with wide primitive IDs first and checks both ranges.
    return (VIS_KIND_TRAD_TRI << 30u) | (pass_bit << 29u)
         | (trad_vis_slot << VIS_INDEXED_PRIM_BITS) | prim_id;
}

float unpackVoxelOpacity(uint meta) {
    return float((meta >> 6u) & 0xFFu) / 255.0;
}

float2 unpackVoxelUv(uint meta) {
    return float2(float((meta >> 14u) & 0x1FFu), float((meta >> 23u) & 0x1FFu)) / 511.0;
}

/// Unpack UE `TSGGX` fitted symmetry axis `AvgNormal` (snorm8x3) + SGGX `ndf_alpha` (`Color.A`, unorm8)!
void unpackNormalAndSggx(uint packed, out float3 out_nrm, out float out_ndf_alpha) {
    int ix = (int(packed << 24u)) >> 24;
    int iy = (int(packed << 16u)) >> 24;
    int iz = (int(packed << 8u))  >> 24;
    out_nrm = normalize(float3(float(ix), float(iy), float(iz)) / 127.0 + float3(0.0, 1e-4, 0.0));
    out_ndf_alpha = clamp(float((packed >> 24u) & 0xFFu) / 255.0, 0.01, 0.99);
}

/// 128-byte scene-agnostic per-frame World Surface Parameter Collection (`GpuWorldSurfaceParams`).
/// Double-buffered per frame-in-flight slot (zero Frame N-1 race!).
struct GpuWorldSurfaceParams {
    float4 triplanar_scales;     // x: base, y: ground, z: coat, w: strata
    float4 coat_altitude;        // x: coat_alt_min, y: coat_alt_max, z: coat_coverage, w: base_normal_strength
    float4 coat_tint_rough;      // rgb: coat_tint, w: coat_roughness
    float4 strata_tint_strength; // rgb: strata_tint, w: strata_strength
    float4 strata_mask_params;   // x: alt_min, y: alt_max, z: slope_min, w: slope_max
    float4 ground_mask_params;   // x: alt_fade_start, y: alt_fade_end, z: slope_min, w: slope_max
    float4 ground_tint_prop_alt; // rgb: ground_tint, w: prop_coat_alt_min
    float4 weather_and_globals;  // x: global_wetness, y: prop_coat_alt_max, z: svt_mip_bias, w: delta_time_s
};

// =============================================================================
// Slim 16 B/px Deferred GBuffer Packing (Octahedral Normal + SGGX Alpha + Vis64 WorldPos)
// Saves 24 B/px (60% VRAM & bandwidth vs 40 B/px) by eliminating GBuf_WorldPos & Visibility_RG32UI!
//   GBuf_Albedo (RGBA16F, 8B): .rgb = albedo/emissive, .a = float(shading) + saturate(metallic)*0.95
//   GBuf_Normal (RGBA16F, 8B): .xy  = octEncode(N),    .z = roughness, .w = -1 (sky) | 0 (tri) | sggx_alpha
// =============================================================================
float2 octSignNotZero(float2 v) {
    return float2((v.x >= 0.0) ? 1.0 : -1.0, (v.y >= 0.0) ? 1.0 : -1.0);
}

float2 octEncode(float3 n) {
    float3 vn = normalize(n + float3(0.0, 1e-6, 0.0));
    float l1 = abs(vn.x) + abs(vn.y) + abs(vn.z);
    float2 p = vn.xy / max(l1, 1e-6);
    if (vn.z < 0.0) {
        p = (1.0 - abs(p.yx)) * octSignNotZero(p);
    }
    return p;
}

float3 octDecode(float2 e) {
    float3 n = float3(e.x, e.y, 1.0 - abs(e.x) - abs(e.y));
    if (n.z < 0.0) {
        n.xy = (1.0 - abs(n.yx)) * octSignNotZero(n.xy);
    }
    return normalize(n);
}

float3 unpackVertexNormal(uint packed) {
    int ix = (int(packed << 16u)) >> 16;
    int iy = (int(packed)) >> 16;
    return octDecode(clamp(float2(float(ix), float(iy)) * (1.0 / 32767.0), -1.0, 1.0));
}

float4 packGbufAlbedo(float3 albedo, uint shading, float metallic) {
    return float4(albedo, float(shading) + saturate(metallic) * 0.95);
}

void unpackGbufAlbedo(float4 raw, out float3 out_albedo, out uint out_shading, out float out_metallic) {
    out_albedo = raw.rgb;
    float a = max(raw.a, 0.0);
    out_shading = min(uint(floor(a)), MATERIAL_BIN_COUNT - 1u);
    out_metallic = saturate(frac(a) / 0.95);
}

float4 packGbufNormal(float3 wn, float roughness, bool is_voxel_brick, float vox_ndf_alpha) {
    float w_tag = is_voxel_brick ? clamp(vox_ndf_alpha, 0.02, 0.98) : 0.0;
    return float4(octEncode(wn), clamp(roughness, 0.08, 0.99), w_tag);
}

bool unpackGbufNormal(
    float4 raw,
    out float3 out_n,
    out float out_rough,
    out bool out_is_sggx,
    out float out_ndf_alpha
) {
    if (raw.w < -0.5) {
        out_n = float3(0.0, 1.0, 0.0);
        out_rough = 1.0;
        out_is_sggx = false;
        out_ndf_alpha = 0.0;
        return false;
    }
    out_n = octDecode(raw.xy);
    out_rough = clamp(raw.z, 0.08, 0.99);
    out_is_sggx = (raw.w > 0.005);
    out_ndf_alpha = out_is_sggx ? clamp(raw.w, 0.02, 0.98) : 0.0;
    return true;
}

/// Reconstruct exact camera-relative world position from canonical 64-bit `vis64_buf` Reverse-Z depth!
/// Works identically for HW DAG triangles, HW bricks, Compute SW bricks, AND traditional meshes.
bool reconstructWorldPosFromVis64(
    GpuCamera cam,
    uint64_t vis64_bda,
    uint2 px,
    uint2 screen_sz,
    out float3 out_pos
) {
    uint64_t v64 = ((uint64_t*)vis64_bda)[px.y * screen_sz.x + px.x];
    if (v64 == 0ull) {
        out_pos = float3(0.0);
        return false;
    }
    float rev_z = asfloat(uint(v64 >> 32ull));
    float2 ndc = (float2(px) + 0.5) / float2(screen_sz) * 2.0 - 1.0;
    float4 wp4 = mul(cam.inv_view_proj, float4(ndc, rev_z, 1.0));
    out_pos = wp4.xyz / max(abs(wp4.w), 1e-6);
    return true;
}

/// 192-byte per-frame Visibility + Per-Pixel Shading Bin + VirtualTexture + WorldSurface BDA descriptor table.
struct GpuVisFrameDesc {
    uint64_t camera_bda;
    uint64_t vis64_bda;
    uint64_t instances_bda;
    uint64_t materials_bda;
    uint64_t skin_mats_bda;
    uint64_t vt_table_bda;
    uint64_t feedback_bda;
    uint64_t vis_tri_p1_bda;
    uint64_t vis_tri_p2_bda;
    uint64_t vis_brick_p1_bda;
    uint64_t vis_brick_p2_bda;
    uint64_t soft_brick_p1_bda;
    uint64_t soft_brick_p2_bda;
    uint64_t trad_vis_p1_bda;
    uint64_t trad_vis_p2_bda;
    uint64_t mat_pixel_list_bda;       // Compacted per-pixel coordinate list (`uint[W*H]`)!
    uint64_t mat_bin_meta_bda;         // `GpuShadingBinMeta[6]` (pixel_count, range_start, scatter_cursor)
    uint64_t mat_args_bda;             // `VkDispatchIndirectCommand[6]` (`ceil(pixel_count / 64), 1, 1`)
    uint64_t cluster_args_bda;
    uint64_t shading_mask_bda;         // Packed 4-bit/pixel 8×8-tile ShadingMask (`8 uints / tile = 0.5 B/px`)!
    uint64_t world_surface_bda;        // Double-buffered `GpuWorldSurfaceParams` (128B global surface uniforms)
    uint64_t svt_feedback_bda;
    uint64_t soft_tri_p1_bda;          // Compute SW micro-triangle cluster jobs (Pass 1)
    uint64_t soft_tri_p2_bda;          // Compute SW micro-triangle cluster jobs (Pass 2)
};

// =============================================================================
// Official UE 5.7+ Paged Unified Tri+Voxel Cluster DAG (`NDAG` v10) + 8-Way Spatial BVH ABI
// =============================================================================
static const uint MESHLET_FLAG_VOXEL_BRICKS   = 1u << 0;
static const uint MESHLET_FLAG_STREAMING_LEAF = 1u << 1;

static const uint ROOT_PAGE_BYTES       = 65536u;
static const uint STREAMING_PAGE_BYTES  = 131072u;
static const uint PHYS_PAGE_ROOT_BIT    = 0x80000000u;
static const uint PHYS_PAGE_INVALID     = 0xFFFFFFFFu;
static const uint CHILD_PAGE_NONE       = 0xFFFFu;
static const uint PAGE_FLAG_HAS_SKIN    = 1u << 0;
static const uint PAGE_FLAG_HAS_VOXELS  = 1u << 1;
static const uint PAGE_FLAG_IS_ROOT     = 1u << 2;
// Mirrors `GeometryStreamingSystem::MAX_STREAMING_PAGES` (1 keep-alive bit per physical streaming slot).
static const uint GEOM_MAX_STREAM_PAGES = 2048u;

// Triangle shadow jobs only. The Rust capacity assertions in GpuSceneCache
// reserve 17 bits for instances and 15 for part+1 (0 = ASSEMBLY_PART_NONE).
// Keep the root bit at 31 and use bits 28..30 above the physical page ID.
uint2 packShadowTriangleJob(uint inst, uint cluster, uint level, uint part) {
    return uint2(inst | ((part + 1u) << 17u), cluster | (level << 28u));
}

uint4 unpackShadowTriangleJob(uint2 job) {
    return uint4(job.x & 0x1ffffu, job.y & 0x8fffffffu,
                 (job.y >> 28u) & 7u, (job.x >> 17u) - 1u);
}

static const uint SHADOW_BRICKS_PER_JOB = 16u;
static const uint MESH_ROW_GROUPS  = 32768u;
static const uint BVH_FANOUT       = 8u;
static const uint BVH_NODES_PER_WG = 8u; // 64 threads / 8 lanes per node

// 80-byte GPU BVH Node with local AABB + 32-bit `bone_mask` for `SkinClusterBounds`
struct GpuBvhNode {
    float4 bounds_sphere;
    float4 lod_sphere;
    float3 box_center;
    float max_error;
    float3 box_extent;
    uint bone_mask;
    uint first_child_or_group;
    uint child_count;
    uint level;
    uint _pad0;
};

// 64-byte self-contained physical page header at byte offset 0 of every 64 KiB Root / 128 KiB Streaming Page
struct GpuGeomPageHeader {
    uint cluster_count;
    uint meshlets_off;
    uint vertices_off;
    uint skin_verts_off;
    uint triangles_off;
    uint bricks_off;
    uint cells_off;
    uint bone_inf_off;
    uint payload_bytes;
    uint page_flags;
    uint runtime_asset_id;
    uint resource_page_idx;
    uint _pad0;
    uint _pad1;
    uint _pad2;
    uint _pad3;
};

// Slim 32-byte Paged GPU Cluster Group (`NDAG` v10) patched atomically by `FFixupChunk`
struct GpuClusterGroup {
    float4 bounds_sphere;
    float geometric_error;
    float parent_error;
    uint resident_page_cluster; // `(is_root << 31) | (phys_page_slot << 9) | first_local_cluster` or `PHYS_PAGE_INVALID`
    uint count_and_page;        // low 16b: cluster_count, high 16b: logical resource_page_idx
};

// 96-byte Unified Cluster (Triangle Meshlet OR Voxel Brick Cluster!) + `ClusterBoneInfluences`
struct GpuMeshlet {
    float4 bounds_sphere;
    float4 lod_sphere;
    float3 box_center;
    float cluster_error;
    float3 box_extent;
    float parent_error;
    uint vertex_offset;        // tri: page-local VertexData offset | voxel: page-local GpuVoxelBrick offset
    uint vertex_count;         // tri: 1..64 unique verts           | voxel: brick count (1..16)
    uint triangle_offset;      // tri: page-local triangles offset  | voxel: page-local base cell offset
    uint triangle_count;       // tri: 1..124 triangles             | voxel: occupied cell count
    uint group_idx;
    uint flags;                // low 16b: MESHLET_FLAG_*, high 16b: child_resource_page_idx (`0xFFFF` = none)
    uint bone_influence_offset;// Offset into page-local `bone_influences[]` (`(bone_idx << 8) | weight_u8`)
    uint bone_influence_count; // 0 = unskinned, 1..12 = influencing bones
};

// 48-byte Official UE Sparse `4×4×4` Voxel Brick with `ReverseBrickBits` & `Brick.BoneIndex`
struct GpuVoxelBrick {
    float4 origin_size;        // xyz: tight local min corner, w: voxel size (m)
    uint rev_occ_lo;           // Low 32 bits of `occ.reverse_bits()` (`ReverseBrickBits.x`)
    uint rev_occ_hi;           // High 32 bits of `occ.reverse_bits()` (`ReverseBrickBits.y`)
    uint bounds_packed;        // lo_xyz (bits 0..5) | hi_xyz (bits 6..11)
    uint joint_idx;            // Dominant skeletal bone index (`0..11`, exact UE `Brick.BoneIndex`)
    uint cell_offset;          // Index into page-local `GpuVoxelCell[]`
    uint cell_count;           // popcount(occ)
    uint _pad0;
    uint _pad1;
};

// 16-byte Voxel Cell with `TSGGX` Normal Distribution (`AvgNormal` + `ndf_alpha`)
struct GpuVoxelCell {
    float2 uv_ao_cls;          // x: palette AO (1 for ordinary UVs), y: class (0=bark, 0.5=needle, 1.0=frost)
    uint packed_normal;        // bits 0..23: snorm8x3 SGGX axis, bits 24..31: unorm8 SGGX `ndf_alpha`
    uint exposed_mask;         // bits 0..5: exposed6, 6..13: coverage_u8, 14..22: uv.x q9, 23..31: uv.y q9
};

// 64-byte per-asset Paged Cluster DAG descriptor (`NDAG` v10): ZERO per-asset cluster/vertex/index VRAM!
struct GpuClusterAsset {
    uint64_t bvh_bda;
    uint64_t groups_bda;
    uint bvh_node_count;
    uint group_count;
    uint meshlet_count;
    uint bvh_depth;
    uint voxel_cluster_count;
    uint root_group_start;
    uint root_group_count;
    float root_max_error;
    uint runtime_asset_id;
    uint num_root_pages;
    uint num_streaming_pages;
    uint flags;
};

uint64_t geomPageBda(GpuCamera cam, uint packed) {
    uint phys_slot = (packed >> 9u) & 0x3FFFFFu;
    if ((packed & PHYS_PAGE_ROOT_BIT) != 0u) {
        return cam.geom_root_pool_bda + uint64_t(phys_slot) * uint64_t(ROOT_PAGE_BYTES);
    }
    return cam.geom_stream_pool_bda + uint64_t(phys_slot) * uint64_t(STREAMING_PAGE_BYTES);
}

uint geomPageLocalCluster(uint packed) {
    return packed & 0x1FFu;
}

void fetchPagedCluster(
    GpuCamera cam,
    uint packed,
    out uint64_t out_page_bda,
    out GpuGeomPageHeader out_hdr,
    out GpuMeshlet out_m
) {
    out_page_bda = geomPageBda(cam, packed);
    out_hdr = *(GpuGeomPageHeader*)out_page_bda;
    uint local_c = geomPageLocalCluster(packed);
    out_m = ((GpuMeshlet*)(out_page_bda + uint64_t(out_hdr.meshlets_off)))[local_c];
}

// Only compare brick references from the same pass and rasterizer.
// The order of the transient scatter queue can change even with a fixed camera.
bool preferBrickHit(GpuCamera cam, uint4* jobs, uint candidate, uint incumbent) {
    bool soft = (candidate & (1u << 28u)) != 0u;
    uint ca = (candidate >> 6u) & 0x3FFFFFu;
    uint cb = (incumbent >> 6u) & 0x3FFFFFu;
    uint4 a = jobs[soft ? ca : (ca >> 3u)];
    uint4 b = jobs[soft ? cb : (cb >> 3u)];
    if (a.x != b.x) return a.x > b.x;
    if (a.w != b.w) return a.w > b.w;
    if (a.y != b.y) {
        if ((a.y >> 9u) != (b.y >> 9u)) {
            uint pageA = (*(GpuGeomPageHeader*)geomPageBda(cam, a.y)).resource_page_idx;
            uint pageB = (*(GpuGeomPageHeader*)geomPageBda(cam, b.y)).resource_page_idx;
            if (pageA != pageB) return pageA > pageB;
        }
        return geomPageLocalCluster(a.y) > geomPageLocalCluster(b.y);
    }
    uint brickA = a.z + (soft ? 0u : (ca & 7u));
    uint brickB = b.z + (soft ? 0u : (cb & 7u));
    if (brickA != brickB) return brickA > brickB;
    return (candidate & 63u) > (incumbent & 63u);
}

void writeBrickHit(GpuCamera cam, uint64_t* vis64, uint px, uint4* jobs, float depth, uint id) {
    uint64_t hit = packVis64(depth, id);
    uint64_t old;
    InterlockedOr(vis64[px], 0ull, old);
    for (;;) {
        if ((hit >> 28ull) == (old >> 28ull)) {
            if (!preferBrickHit(cam, jobs, id, uint(old))) return;
        } else if (hit <= old) {
            return;
        }
        uint64_t observed;
        InterlockedCompareExchange(vis64[px], old, hit, observed);
        if (observed == old) return;
        old = observed;
    }
}

// Mark a resident 128 KiB streaming physical page hot in the GPU LRU keep-alive bitmask!
void markGeomPageUsed(GpuCamera cam, uint packed) {
    if ((packed & PHYS_PAGE_ROOT_BIT) != 0u || packed == PHYS_PAGE_INVALID || cam.geom_page_used_bits_bda == 0) {
        return;
    }
    uint phys_slot = (packed >> 9u) & 0x3FFFFFu;
    if (phys_slot >= GEOM_MAX_STREAM_PAGES) return;
    uint word_idx = phys_slot >> 5u;
    uint bit_mask = 1u << (phys_slot & 31u);
    uint* bits = (uint*)cam.geom_page_used_bits_bda;
    if ((bits[word_idx] & bit_mask) == 0u) {
        uint dummy;
        InterlockedOr(bits[word_idx], bit_mask, dummy);
    }
}

// Independent feedback tables share this format. Slot zero counts failed
// probes. Both first and later writers update the weight atomically.
void requestPage(uint64_t bda, uint mask, uint key, uint weight, bool accumulate) {
    uint* table = (uint*)bda;
    uint hash = key * 2654435761u;
    hash ^= hash >> 16u;
    for (uint p = 0u; p < 32u; ++p) {
        uint offset = 2u + 2u * ((hash + p) & mask);
        uint prev;
        InterlockedCompareExchange(table[offset], 0u, key, prev);
        if (prev == key || prev == 0u) {
            if (accumulate) InterlockedAdd(table[offset + 1u], weight);
            else InterlockedMax(table[offset + 1u], weight);
            return;
        }
    }
    InterlockedAdd(table[0], 1u);
}

void emitGeomPageRequest(GpuCamera cam, uint asset, uint page, float error, bool shadow) {
    if (cam.geom_feedback_bda == 0 || page == CHILD_PAGE_NONE || (shadow && cam.shadow_streaming == 0u)) return;
    uint key = ((asset << 16u) | page) + 1u;
    uint priority = uint(clamp(error * 64.0, 1.0, 32700.0)) + (shadow ? 0u : 32768u);
    requestPage(cam.geom_feedback_bda, cam.feedback_mask, key, priority, false);
}

// Exact 3×3 inverse (matching UE `VoxelInverse` for brick ray-space & `ReconstructVoxel` velocity!)
float3x3 invert3x3(float3x3 m) {
    float3 c0 = float3(m[0][0], m[1][0], m[2][0]);
    float3 c1 = float3(m[0][1], m[1][1], m[2][1]);
    float3 c2 = float3(m[0][2], m[1][2], m[2][2]);
    float3 r0 = cross(c1, c2);
    float3 r1 = cross(c2, c0);
    float3 r2 = cross(c0, c1);
    float det = dot(c0, r0);
    float inv_det = (abs(det) > 1e-10) ? (1.0 / det) : 0.0;
    return float3x3(r0 * inv_det, r1 * inv_det, r2 * inv_det);
}

// Maximum uniform scale factor of a camera-relative model matrix
float modelMaxScale(float4x4 m) {
    float sx = length(float3(m[0][0], m[1][0], m[2][0]));
    float sy = length(float3(m[0][1], m[1][1], m[2][1]));
    float sz = length(float3(m[0][2], m[1][2], m[2][2]));
    return max(max(sx, sy), max(sz, 0.001));
}

// =============================================================================
// Official UE Nanite Skinning Culling Bounds (`NaniteClusterCulling.usf:155-221`)
// =============================================================================
float3 transformAabbExtent(float4x4 m, float3 ext) {
    return float3(
        abs(m[0][0]) * ext.x + abs(m[0][1]) * ext.y + abs(m[0][2]) * ext.z,
        abs(m[1][0]) * ext.x + abs(m[1][1]) * ext.y + abs(m[1][2]) * ext.z,
        abs(m[2][0]) * ext.x + abs(m[2][1]) * ext.y + abs(m[2][2]) * ext.z
    );
}

/// Official UE `SkinNodeBounds`: conservative union of `(box_center, box_extent)` across all
/// bones present in `bone_mask` so swaying foliage branches NEVER falsely frustum-cull!
void skinBvhNodeBounds(
    uint64_t skin_mats_bda,
    GpuDrawInstance inst,
    float4x4 model,
    GpuBvhNode node,
    out float3 out_world_c,
    out float out_world_r
) {
    float sc = modelMaxScale(model);
    uint skin_cnt = instSkinCount(inst);
    if (hasSkinPalette(inst, skin_mats_bda) && node.bone_mask != 0u) {
        float4x4* skins = (float4x4*)skin_mats_bda;
        float3 bmin = float3(1e20, 1e20, 1e20);
        float3 bmax = float3(-1e20, -1e20, -1e20);
        uint mask = node.bone_mask;
        while (mask != 0u) {
            uint bit = firstbitlow(mask);
            mask &= (mask - 1u);
            if (bit < skin_cnt) {
                float4x4 bm = skins[inst.skin_offset + bit];
                float3 c = mul(bm, float4(node.box_center, 1.0)).xyz;
                float3 d = transformAabbExtent(bm, node.box_extent);
                bmin = min(bmin, c - d);
                bmax = max(bmax, c + d);
            }
        }
        if (bmax.x >= bmin.x) {
            float3 lc = 0.5 * (bmin + bmax);
            float3 le = 0.5 * (bmax - bmin);
            out_world_c = mul(model, float4(lc, 1.0)).xyz;
            out_world_r = length(le) * sc + 0.35;
            return;
        }
    }
    out_world_c = mul(model, float4(node.bounds_sphere.xyz, 1.0)).xyz;
    out_world_r = node.bounds_sphere.w * sc + 0.35;
}

/// Official UE `SkinClusterBounds` (`NaniteClusterCulling.usf:164-184` & `NaniteVertexDeformation.ush`):
/// - For Voxel Clusters: evaluates `SampleVoxelPerClusterSkinningTransform` (weighted blend of `VoxelBoneInfluences`).
/// - For Triangle Clusters: evaluates conservative union AABB over every `ClusterBoneInfluence`!
void skinClusterBounds(
    uint64_t skin_mats_bda,
    GpuDrawInstance inst,
    float4x4 model,
    uint64_t page_bda,
    GpuGeomPageHeader hdr,
    GpuMeshlet m,
    out float3 out_world_c,
    out float out_world_r
) {
    float sc = modelMaxScale(model);
    uint skin_cnt = instSkinCount(inst);
    if (hasSkinPalette(inst, skin_mats_bda)
        && hdr.bone_inf_off != 0u && m.bone_influence_count > 0u) {
        float4x4* skins = (float4x4*)skin_mats_bda;
        uint* infs = (uint*)(page_bda + uint64_t(hdr.bone_inf_off));
        uint cnt = min(m.bone_influence_count, 12u);

        if ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0u) {
            float4x4 blend = float4x4(0.0);
            float wsum = 0.0;
            for (uint i = 0u; i < cnt; ++i) {
                uint packed = infs[m.bone_influence_offset + i];
                uint bidx = min(packed >> 8u, skin_cnt - 1u);
                float w = float(packed & 0xFFu) / 255.0;
                blend += skins[inst.skin_offset + bidx] * w;
                wsum += w;
            }
            if (wsum > 1e-4) {
                blend *= (1.0 / wsum);
                float3 lc = mul(blend, float4(m.box_center, 1.0)).xyz;
                float3 le = transformAabbExtent(blend, m.box_extent);
                out_world_c = mul(model, float4(lc, 1.0)).xyz;
                out_world_r = length(le) * sc + 0.30;
                return;
            }
        } else {
            float3 bmin = float3(1e20, 1e20, 1e20);
            float3 bmax = float3(-1e20, -1e20, -1e20);
            for (uint i = 0u; i < cnt; ++i) {
                uint packed = infs[m.bone_influence_offset + i];
                uint bidx = min(packed >> 8u, skin_cnt - 1u);
                float4x4 bm = skins[inst.skin_offset + bidx];
                float3 c = mul(bm, float4(m.box_center, 1.0)).xyz;
                float3 d = transformAabbExtent(bm, m.box_extent);
                bmin = min(bmin, c - d);
                bmax = max(bmax, c + d);
            }
            if (bmax.x >= bmin.x) {
                float3 lc = 0.5 * (bmin + bmax);
                float3 le = 0.5 * (bmax - bmin);
                out_world_c = mul(model, float4(lc, 1.0)).xyz;
                out_world_r = length(le) * sc + 0.25;
                return;
            }
        }
    }
    out_world_c = mul(model, float4(m.bounds_sphere.xyz, 1.0)).xyz;
    out_world_r = m.bounds_sphere.w * sc + 0.25;
}

// =============================================================================
// Official UE Logarithmic Depth Bucket Mapping (`NaniteClusterCulling.usf:299-312`)
// Maps view-space forward depth `Z` into `[0..63]` (`0` = closest, `63` = farthest)
// for Front-to-Back depth-bucketed voxel rasterization with Early-Z rejection!
// =============================================================================
uint depthToBucket(float view_z) {
    const float MIN_Z = 2.0;
    const float MAX_Z = 2500.0;
    float cz = clamp(view_z, MIN_Z, MAX_Z);
    const float A = 1.0 / (log2(MAX_Z) - log2(MIN_Z));
    const float B = -log2(MIN_Z) * A;
    float t = log2(cz) * A + B;
    return uint(clamp(int(floor(t * float(DEPTH_BUCKET_COUNT))), 0, int(DEPTH_BUCKET_COUNT) - 1));
}

// =============================================================================
// Official UE 2D Morton / Z-Order Curve (`MortonCode.ush::MortonDecode`)
// Used by Per-Pixel Material Shading Binning for L1 VisBuffer & Texture locality!
// =============================================================================
uint compactBits1By1(uint x) {
    x &= 0x55555555u;
    x = (x ^ (x >> 1u)) & 0x33333333u;
    x = (x ^ (x >> 2u)) & 0x0F0F0F0Fu;
    return x;
}

uint2 decodeMorton2D(uint idx) {
    return uint2(compactBits1By1(idx), compactBits1By1(idx >> 1u));
}

// =============================================================================
// Official UE Analytic SGGX Microflake Functions (`Engine/Shaders/Private/SGGX.ush`)
// =============================================================================
float sggxProjectedArea(float a2, float NoV) {
    return sqrt(max(NoV * NoV + a2 * (1.0 - NoV * NoV), 1e-6));
}

float sggxConvolve(float geo_a2, float mat_a2) {
    float geo_a = sqrt(max(geo_a2, 1e-6));
    float mat_a = sqrt(max(mat_a2, 1e-6));
    return (geo_a2 + geo_a * mat_a + mat_a2) / max(1.0 + geo_a * mat_a + geo_a2 * mat_a2, 1e-5);
}

float3x3 buildTangentBasis(float3 N) {
    float3 up = (abs(N.y) < 0.999) ? float3(0.0, 1.0, 0.0) : float3(1.0, 0.0, 0.0);
    float3 T = normalize(cross(up, N));
    float3 B = cross(N, T);
    return float3x3(T, B, N);
}

// Project local-space geometric error (meters) onto screen pixels for Nanite DAG LOD Cut!
float projectErrorPixels(GpuCamera cam, float4x4 model, float4 lod_sphere, float error_m) {
    if (error_m >= 1e30) return 1e30;
    if (error_m <= 0.0) return 0.0;
    float sc = modelMaxScale(model);
    float3 center = mul(model, float4(lod_sphere.xyz, 1.0)).xyz;
    float dist = max(length(center) - lod_sphere.w * sc, 0.25);
    float focal_px = 0.5 * float(cam.screen_and_counts.y) * abs(cam.proj[1][1]);
    return (error_m * sc * focal_px) / dist;
}

// 5-plane Reverse-Z camera frustum sphere test
bool sphereVisibleFrustum(GpuCamera cam, float3 center_rel, float radius) {
    [unroll]
    for (int i = 0; i < 5; ++i) {
        float4 p = cam.frustum_planes[i];
        if (dot(p.xyz, center_rel) + p.w < -radius) return false;
    }
    return true;
}

// Conservative clip-space screen extent of an AABB enclosing `(center_rel, radius)`.
// Returns `false` if any corner crosses/sits behind the near clip plane (`clip.w <= 0.1`),
// guaranteeing that SW rasterizers NEVER receive near-plane-straddling or oversized primitives!
bool projectSphereScreenExtent(
    GpuCamera cam,
    float3 center_rel,
    float radius,
    out float out_max_px,
    out float out_min_w
) {
    float2 ndc_lo = float2(1e10, 1e10);
    float2 ndc_hi = float2(-1e10, -1e10);
    float min_w = 1e30;
    [unroll]
    for (uint k = 0u; k < 8u; ++k) {
        float3 sgn = float3(
            (k & 1u) != 0u ? 1.0 : -1.0,
            (k & 2u) != 0u ? 1.0 : -1.0,
            (k & 4u) != 0u ? 1.0 : -1.0
        );
        float4 clip = mul(cam.view_proj, float4(center_rel + sgn * radius, 1.0));
        if (clip.w <= 0.1) {
            out_max_px = 1e10;
            out_min_w = 0.0;
            return false;
        }
        min_w = min(min_w, clip.w);
        float2 ndc = clip.xy / clip.w;
        ndc_lo = min(ndc_lo, ndc);
        ndc_hi = max(ndc_hi, ndc);
    }
    float2 ext_px = (ndc_hi - ndc_lo) * 0.5 * float2(cam.screen_and_counts.xy);
    out_max_px = max(ext_px.x, ext_px.y);
    out_min_w = min_w;
    return true;
}

// Shared Reverse-Z Hi-Z Occlusion test usable by BVH8 node culling AND per-cluster culling!
bool sphereOccludedByHiZ(
    GpuCamera cam,
    uint64_t hiz_bda,
    uint hiz_width,
    uint hiz_height,
    uint hiz_footer_offset,
    float3 center_rel,
    float radius,
    bool use_prev_rebase
) {
    if (hiz_bda == 0 || hiz_width == 0u || hiz_height == 0u) return false;
    if (radius > 92.0 || length(center_rel) < (radius + 4.5)) return false;

    float* hiz = (float*)hiz_bda;
    if (hiz[hiz_footer_offset + 19u] < 0.5) return false;

    float4x4 vp;
    [unroll]
    for (uint col = 0u; col < 4u; ++col) {
        vp[0][col] = hiz[hiz_footer_offset + col * 4u + 0u];
        vp[1][col] = hiz[hiz_footer_offset + col * 4u + 1u];
        vp[2][col] = hiz[hiz_footer_offset + col * 4u + 2u];
        vp[3][col] = hiz[hiz_footer_offset + col * 4u + 3u];
    }

    float3 c = center_rel;
    if (use_prev_rebase) {
        float3 prev_cam = float3(
            hiz[hiz_footer_offset + 16u],
            hiz[hiz_footer_offset + 17u],
            hiz[hiz_footer_offset + 18u]
        );
        c += (cam.camera_world_pos.xyz - prev_cam);
    }

    float2 ndc_lo = float2(1.0, 1.0);
    float2 ndc_hi = float2(-1.0, -1.0);
    float nearest_z = 0.0;

    [unroll]
    for (uint k = 0u; k < 8u; ++k) {
        float3 sgn = float3(
            (k & 1u) != 0u ? 1.0 : -1.0,
            (k & 2u) != 0u ? 1.0 : -1.0,
            (k & 4u) != 0u ? 1.0 : -1.0
        );
        float4 clip = mul(vp, float4(c + sgn * radius, 1.0));
        if (clip.w <= 0.05 || clip.z >= clip.w) return false;
        float3 ndc = clip.xyz / clip.w;
        ndc_lo = min(ndc_lo, ndc.xy);
        ndc_hi = max(ndc_hi, ndc.xy);
        nearest_z = max(nearest_z, ndc.z);
    }

    if (ndc_lo.x < -0.99 || ndc_lo.y < -0.99 || ndc_hi.x > 0.99 || ndc_hi.y > 0.99
        || ndc_lo.x > ndc_hi.x || ndc_lo.y > ndc_hi.y) {
        return false;
    }

    uint2 sz = uint2(hiz_width, hiz_height);
    uint2 a = min(uint2(floor((ndc_lo * 0.5 + 0.5) * float2(sz))), sz - 1u);
    uint2 b = min(uint2(ceil((ndc_hi * 0.5 + 0.5) * float2(sz))), sz - 1u);

    uint offset = 0u;
    while ((b.x - a.x) > 1u || (b.y - a.y) > 1u) {
        offset += sz.x * sz.y;
        sz = max((sz + 1u) / 2u, uint2(1u, 1u));
        a /= 2u;
        b /= 2u;
        if (sz.x == 1u && sz.y == 1u) break;
    }

    float farthest = 1.0;
    for (uint y = a.y; y <= b.y; ++y) {
        for (uint x = a.x; x <= b.x; ++x) {
            farthest = min(farthest, hiz[offset + y * sz.x + x]);
        }
    }
    return (nearest_z + 0.000012) < farthest;
}

void decodeTradTri(GpuVisFrameDesc vf, uint id, out uint inst_idx, out uint prim_id) {
    if ((id >> 30u) == VIS_KIND_DIRECT_TRI) {
        inst_idx = (id & 0x3FFFFFFFu) >> VIS_DIRECT_PRIM_BITS;
        prim_id = id & ((1u << VIS_DIRECT_PRIM_BITS) - 1u);
    } else {
        uint slot = (id & 0x1FFFFFFFu) >> VIS_INDEXED_PRIM_BITS;
        inst_idx = ((id >> 29u) & 1u) == 0u
            ? ((uint*)vf.trad_vis_p1_bda)[slot]
            : ((uint*)vf.trad_vis_p2_bda)[slot];
        prim_id = id & ((1u << VIS_INDEXED_PRIM_BITS) - 1u);
    }
}

// Decode `(instance_idx, assembly_part_slot)` from canonical 64-bit Visibility Buffer `vis_id` across ALL 4 geometry kinds!
void decodeVisInstanceAndPart(
    GpuVisFrameDesc vf,
    uint vis_id,
    out uint out_inst_idx,
    out uint out_part_slot
) {
    uint kind = vis_id >> 30u;
    uint pass_bit = (vis_id >> 29u) & 1u;
    if (kind == VIS_KIND_DAG_TRI) {
        uint raw_slot = (vis_id >> 7u) & 0x3FFFFFu;
        bool is_soft_tri = (raw_slot & VIS_DAG_SOFT_BIT) != 0u;
        uint slot = raw_slot & 0x1FFFFFu;
        uint4 job;
        if (is_soft_tri) {
            job = (pass_bit == 0u)
                ? ((uint4*)vf.soft_tri_p1_bda)[slot]
                : ((uint4*)vf.soft_tri_p2_bda)[slot];
        } else {
            job = (pass_bit == 0u)
                ? ((uint4*)vf.vis_tri_p1_bda)[slot]
                : ((uint4*)vf.vis_tri_p2_bda)[slot];
        }
        out_inst_idx = job.x;
        out_part_slot = job.w;
    } else if (kind == VIS_KIND_BRICK) {
        uint is_soft = (vis_id >> 28u) & 1u;
        if (is_soft != 0u) {
            uint soft_idx = (vis_id >> 6u) & 0x3FFFFFu;
            uint4 job = (pass_bit == 0u)
                ? ((uint4*)vf.soft_brick_p1_bda)[soft_idx]
                : ((uint4*)vf.soft_brick_p2_bda)[soft_idx];
            out_inst_idx = job.x;
            out_part_slot = job.w;
        } else {
            uint job_slot = (vis_id >> 9u) & 0x7FFFFu;
            uint4 job = (pass_bit == 0u)
                ? ((uint4*)vf.vis_brick_p1_bda)[job_slot]
                : ((uint4*)vf.vis_brick_p2_bda)[job_slot];
            out_inst_idx = job.x;
            out_part_slot = job.w;
        }
    } else {
        uint prim_id;
        decodeTradTri(vf, vis_id, out_inst_idx, prim_id);
        out_part_slot = ASSEMBLY_PART_NONE;
    }
}

// Publish indirect mesh-task dispatch dimensions with 2D row wrapping (`ROW_GROUPS = 32768`)!
void publishMeshIndirect(uint* args, uint slot) {
    uint total = slot + 1u;
    uint gx = min(total, MESH_ROW_GROUPS);
    uint gy = (total + MESH_ROW_GROUPS - 1u) / MESH_ROW_GROUPS;
    uint dummy;
    InterlockedMax(args[0], gx, dummy);
    InterlockedMax(args[1], gy, dummy);
    args[2] = 1u;
}

// Publish indirect compute dispatch X dimension (`ceil((slot + 1) / group_size)`)
void publishComputeIndirect(uint* args, uint slot, uint group_size) {
    uint groups = (slot + 1u + group_size - 1u) / group_size;
    uint dummy;
    InterlockedMax(args[0], groups, dummy);
    args[1] = 1u;
    args[2] = 1u;
}

// =============================================================================
// Virtual Shadow Map (VSM) 5-Level Camera-Centered Clipmap ABI (UE5 / render_lab)
// =============================================================================
static const uint VSM_GRID_SIDE = 8u;
static const uint VSM_PAGE_TEXELS = 128u;
static const uint VSM_TOTAL_PAGES = VSM_GRID_SIDE * VSM_GRID_SIDE * VSM_LEVELS;
static const uint VSM_MASK_WORDS = VSM_TOTAL_PAGES / 32u;
static const float FAR_BIAS_MAX = 1.35;
static const float FAR_PCF_RADIUS = 1.85;
static const float VSM_BIAS_MAX = 0.30;
static const float VSM_BLEND_WIDTH = 0.9;

uint2 farReceiverTile(float2 uv) {
    return min(uint2(saturate(uv) * float(FAR_RECEIVER_SIDE)), uint2(FAR_RECEIVER_SIDE - 1u));
}
static const uint VSM_POOL_CAPACITY = 256u;
static const uint VSM_POOL_TILES_X = 16u;

struct GpuVsmFrame {
    float4x4 world_to_sun;
    int4 levels[VSM_LEVELS];
    uint4 limits;
    float4 view_center;
    float4 cascade_params;
};

float vsmPageWidth(GpuVsmFrame f, uint l) {
    return asfloat(f.levels[l].z);
}

uint vsmPageId(GpuVsmFrame f, int2 abs_page, uint l) {
    int2 p = abs_page - f.levels[l].xy;
    int n = int(f.limits.x);
    if (p.x < 0 || p.y < 0 || p.x >= n || p.y >= n) return 0xFFFFFFFFu;
    return l * uint(n * n) + uint(p.y) * uint(n) + uint(p.x);
}

uint vsmFirstLevel(GpuVsmFrame f, float2 light_xy) {
    float edge = float(f.limits.x) * 0.5 - 0.75;
    [unroll]
    for (uint l = 0u; l + 1u < VSM_LEVELS; ++l) {
        float2 d = abs(light_xy - f.view_center.xy) / max(vsmPageWidth(f, l), 1.0);
        if (max(d.x, d.y) < edge) return l;
    }
    return VSM_LEVELS - 1u;
}

bool vsmPageCoords(GpuVsmFrame f, float2 light_xy, uint l, out int2 local_page, out float2 page_uv) {
    float pw = max(vsmPageWidth(f, l), 1.0);
    float2 pf = light_xy / pw - float2(f.levels[l].xy);
    float2 fl = floor(pf);
    local_page = int2(fl);
    page_uv = saturate(pf - fl);
    int n = int(f.limits.x);
    return local_page.x >= 0 && local_page.y >= 0 && local_page.x < n && local_page.y < n;
}

float3 srgbToLinear(float3 c) {
    return pow(max(c, 0.0), 2.2);
}

float3 linearToSrgb(float3 c) {
    return pow(max(c, 0.0), 1.0 / 2.2);
}

float3 acesFilmic(float3 x) {
    const float a = 2.51;
    const float b = 0.03;
    const float c = 2.43;
    const float d = 0.59;
    const float e = 0.14;
    return saturate((x * (a * x + b)) / (x * (c * x + d) + e));
}

// Page-local virtual shadow rendering. A view covers one 8x8 clipmap and
// fragments translate their virtual coordinates through the current table.
struct VsmRaster {
    uint64_t frame;
    uint64_t mapping;
    uint64_t depth;
};

static const uint VSM_LAYER_TEXELS = VSM_POOL_CAPACITY * VSM_PAGE_TEXELS * VSM_PAGE_TEXELS;
static const uint VSM_DYNAMIC = 0x10000u;
static const uint VSM_WRITE_STATIC = 0x20000u;
static const uint VSM_WRITE_DYNAMIC = 0x40000u;
static const uint VSM_LEVEL_RES = VSM_GRID_SIDE * VSM_PAGE_TEXELS;

bool vsmDynamic(GpuDrawInstance inst) {
    return inst.prev_model_idx != 0xFFFFFFFFu ||
        (inst.skin_offset != 0xFFFFFFFFu && (instFlags(inst) & INST_FLAG_VSM_STATIC_SKIN) == 0u);
}

// Render relative to the camera. Reconstruct absolute light-space Z only
// when writing a cache entry so camera movement does not change cached depth.
float4x4 vsmProjection(GpuCamera cam, GpuVsmFrame f, uint level) {
    float scale = 2.0 / (vsmPageWidth(f, level) * float(VSM_GRID_SIDE));
    float3 eye = mul(f.world_to_sun, float4(cam.camera_world_pos.xyz, 1.0)).xyz;
    float2 offset = eye.xy * scale - float2(f.levels[level].xy) * (2.0 / float(VSM_GRID_SIDE)) - 1.0;
    return float4x4(
        float4(f.world_to_sun[0].xyz * scale, offset.x),
        float4(f.world_to_sun[1].xyz * scale, offset.y),
        float4(f.world_to_sun[2].xyz / 4096.0, 0.5 + (eye.z - f.view_center.z) / 4096.0),
        float4(0.0, 0.0, 0.0, 1.0));
}

uint vsmDepthIndex(uint slot, uint2 texel) {
    return slot * VSM_PAGE_TEXELS * VSM_PAGE_TEXELS
        + (texel.y % VSM_PAGE_TEXELS) * VSM_PAGE_TEXELS + texel.x % VSM_PAGE_TEXELS;
}

void writeVsmDepth(VsmRaster raster, uint view, uint2 pixel, float reverseZ) {
    uint level = view & 0xffu;
    bool dynamic = (view & VSM_DYNAMIC) != 0u;
    uint2 page = pixel / VSM_PAGE_TEXELS;
    uint id = level * 64u + page.y * VSM_GRID_SIDE + page.x;
    uint entry = ((uint*)raster.mapping)[id];
    if ((entry & (dynamic ? VSM_WRITE_DYNAMIC : VSM_WRITE_STATIC)) == 0u) return;
    uint index = vsmDepthIndex((entry & 0xffffu) - 1u, pixel) + (dynamic ? VSM_LAYER_TEXELS : 0u);
    float z = (reverseZ - 0.5) * 4096.0 + (*(GpuVsmFrame*)raster.frame).view_center.z;
    // Monotone float -> uint (including negative heights). Zero is reserved for empty.
    uint bits = asuint(z);
    uint key = bits ^ ((bits & 0x80000000u) != 0u ? 0xffffffffu : 0x80000000u);
    InterlockedMax(((uint*)raster.depth)[index], key);
}

// Compact 64-bit rectangle in the current clipmap. Both the culler and
// cache invalidation use the same light-space axes and page origins.
uint64_t vsmCoverage(GpuVsmFrame f, uint level, float2 xy, float radius) {
    float pw = vsmPageWidth(f, level);
    int2 lo = max(int2(floor((xy - radius) / pw)) - f.levels[level].xy, int2(0));
    int2 hi = min(int2(floor((xy + radius) / pw)) - f.levels[level].xy, int2(7));
    if (any(lo > hi)) return 0ull;
    uint64_t columns = uint64_t((2u << uint(hi.x)) - (1u << uint(lo.x))) * 0x0101010101010101ull;
    return columns & (0xffffffffffffffffull << (8 * lo.y)) & (0xffffffffffffffffull >> (8 * (7 - hi.y)));
}
