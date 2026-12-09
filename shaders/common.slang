// Shared Bindless + BDA ABI across all modular render passes.
// Descriptor Set 0 (global long-lived BindlessHeap):
//   binding 0: SampledImage2D[]
//   binding 1: StorageImage2D[] (RWTexture2D)
//   binding 2: SamplerState[]   (0=linear, 1=nearest, 2=shadow_cmp)

[[vk::binding(0, 0)]] Texture2D<float4> gTextures[];
[[vk::binding(1, 0)]] RWTexture2D<float4> gStorageImages[];
[[vk::binding(2, 0)]] SamplerState gSamplers[];

struct VertexData {
    float3 pos;
    float _p0;
    float3 normal;
    float _p1;
    float2 uv;
    float2 _p2;
    uint4 joints;
    float4 weights;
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
    float4 jitter_and_flags;   // xy: jitter_uv, z: taa_blend, w: denoise_mode
};

struct GpuLight {
    float4 pos_and_range;      // xyz: camera-relative pos, w: range
    float4 dir_and_type;       // xyz: normalized aim dir, w: encoded type (0..6)
    float4 color_and_power;    // rgb: linear color, w: intensity
    float4 shape_params;       // x: radius/width, y: height/cos_inner, z: cos_outer/sky_frac, w: two_sided
};

struct GpuMaterial {
    float4 base_color;         // rgba
    float4 pbr_params;         // x: metallic, y: roughness, z: alpha_cutoff, w: shading_model
    float4 emissive_and_flags; // rgb: emissive, w: outline_mode
    uint4 tex_slots;           // x: albedo, y: palette, z: normal_gl, w: orm (R=AO, G=Rough, B=Met)
    uint4 extra_slots;         // x: detail_a (snow), y: detail_b (red cliff), z: detail_c (forest), w: flags (bit0: double_sided, bit1: alpine_biome)
};

struct GpuDrawInstance {
    float4x4 model;            // camera-relative
    float4x4 prev_model;       // previous frame camera-relative
    float4 tint;               // linear RGBA multiplier
    float4 bounds_sphere;      // xyz: camera-relative world center, w: world bounding radius
    uint64_t vertex_bda;
    uint64_t index_bda;        // BDA of uint32[] (for Visibility Buffer triangle vertex fetch!)
    uint64_t cluster_asset_bda;// 0 = traditional draw, non-zero = BDA of GpuClusterAsset (BVH+DAG+MeshShader!)
    uint material_idx;
    uint entity_id_lo;
    uint tags_lo;
    uint skin_offset;          // 0xFFFFFFFF = unskinned
    uint skin_count;
    uint flags;                // bit0: foliage, bit1: water, bit2: outline, bit3: proxy, bit4: cast_shadow, bit5: far_shadow
    uint batch_idx;            // GPU indirect draw batch index
    uint batch_base_instance;  // base slice into visible_indices[]
    uint _pad0;
    uint _pad1;
};

static const uint TAG_OUTLINE       = 1u << 26;
static const uint TAG_VOXEL_FOLIAGE = 1u << 28;
static const uint TAG_EMITTER       = 1u << 31;

static const uint SHADING_PBR     = 0u;
static const uint SHADING_TOON    = 1u;
static const uint SHADING_FOLIAGE = 2u;
static const uint SHADING_WATER   = 3u;
static const uint SHADING_EMITTER = 4u;
static const uint SHADING_TERRAIN = 5u;
static const uint MATERIAL_BIN_COUNT = 6u;

// =============================================================================
// UE 5.7 Canonical 64-Bit Visibility Buffer (`UVisBuffer64`) ABI
// High 32 bits: asuint(reverse_z_depth) -> single InterlockedMax = Depth + Vis!
// Low  32 bits: vis_id:
//   kind 0b00: DAG Cluster Meshlet Triangle (pass:1, slot:22, tri:7)
//   kind 0b01: 4×4×4 Voxel Brick Cell HW/SW (pass:1, soft:1, job:19, b:3, bit:6)
//   kind 0b10: Traditional Mesh Triangle    (pass:1, trad_slot:16, prim:13)
//   kind 0b11: Cartoon Outline Hull         (inst_idx:30)
// =============================================================================
static const uint VIS_KIND_DAG_TRI  = 0u;
static const uint VIS_KIND_BRICK    = 1u;
static const uint VIS_KIND_TRAD_TRI = 2u;
static const uint VIS_KIND_OUTLINE  = 3u;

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

uint packVisTradTri(uint pass_bit, uint trad_vis_slot, uint prim_id) {
    return (VIS_KIND_TRAD_TRI << 30u)
         | ((pass_bit & 1u) << 29u)
         | ((trad_vis_slot & 0xFFFFu) << 13u)
         | (prim_id & 0x1FFFu);
}

uint packVisOutline(uint inst_idx) {
    return (VIS_KIND_OUTLINE << 30u) | (inst_idx & 0x3FFFFFFFu);
}

float unpackVoxelOpacity(uint meta) {
    return float((meta >> 6u) & 0xFFu) / 255.0;
}

float2 unpackVoxelUv(uint meta) {
    return float2(float((meta >> 14u) & 0x1FFu), float((meta >> 23u) & 0x1FFu)) / 511.0;
}

/// 144-byte per-frame Visibility + Material + VirtualTexture BDA descriptor table
/// shared by `material_classify.slang` and `material_resolve.slang` (keeps push constants <= 48B!).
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
    uint64_t mat_tile_lists_bda;
    uint64_t mat_args_bda;
    uint64_t cluster_args_bda;
};

// =============================================================================
// Nanite / UE 5.7 Cluster DAG + 8-Way Spatial BVH + 4×4×4 Sparse Voxel Brick ABI
// =============================================================================
static const uint GROUP_FLAG_RESIDENT          = 1u << 0;
static const uint GROUP_FLAG_VOXEL_REPLACEMENT = 1u << 1;

static const uint MESHLET_FLAG_SKINNED       = 1u << 0;
static const uint MESHLET_FLAG_ROOT_FALLBACK = 1u << 1;
static const uint MESHLET_FLAG_VOXEL_BRICKS  = 1u << 2;

static const uint MESH_ROW_GROUPS = 32768u;
static const uint BVH_FANOUT      = 8u;
static const uint BVH_NODES_PER_WG = 8u; // 64 threads / 8 lanes per node

struct GpuBvhNode {
    float4 bounds_sphere;      // local-space tight enclosing sphere
    float4 lod_sphere;         // monotonic LOD error domain sphere
    float max_error;           // max descendant parent_error
    uint first_child_or_group; // child node base (child_count > 0) or GpuClusterGroup idx (child_count == 0)
    uint child_count;          // 1..8 internal, 0 leaf
    uint level;
};

struct GpuClusterGroup {
    float4 bounds_sphere;
    float geometric_error;
    float parent_error;
    uint first_cluster;
    uint cluster_count;
    uint lod_level;
    uint page_unit_id;
    uint flags;
    uint finer_group_hint;
};

struct GpuMeshlet {
    float4 bounds_sphere;
    float4 lod_sphere;
    uint vertex_offset;        // tri: meshlet_vertices offset | voxel: voxel_bricks offset
    uint vertex_count;         // tri: 1..64 unique verts      | voxel: brick count
    uint triangle_offset;      // tri: meshlet_triangles off   | voxel: base cell offset
    uint triangle_count;       // tri: 1..64 triangles         | voxel: occupied cell count
    float cluster_error;
    float parent_error;
    uint group_idx;
    uint flags;
};

struct GpuVoxelBrick {
    float4 origin_size;        // xyz: local min corner, w: cell size (m)
    uint occ_lo;               // bits 0..31 of 4x4x4 occupancy (x + 4*y + 16*z)
    uint occ_hi;               // bits 32..63
    uint bounds_packed;        // lo_xyz (bits 0..5) | hi_xyz (bits 6..11)
    uint joint_idx;            // foliage skeletal bone index (0..3) — zero WPO!
    uint cell_offset;          // index into GpuVoxelCell[]
    uint cell_count;           // popcount(occ)
    uint _pad0;
    uint _pad1;
};

struct GpuVoxelCell {
    float2 uv_ao_cls;          // x: 26-neighbor volumetric AO, y: class (0=bark, 0.5=needle, 1.0=frost)
    uint packed_normal;        // snorm8x4 area-weighted smooth foliage normal
    uint exposed_mask;         // 6-bit exposed face mask (-X,+X,-Y,+Y,-Z,+Z)
};

struct GpuClusterAsset {
    uint64_t bvh_bda;
    uint64_t groups_bda;
    uint64_t meshlets_bda;
    uint64_t vertices_bda;
    uint64_t meshlet_verts_bda;
    uint64_t meshlet_tris_bda;
    uint64_t bricks_bda;
    uint64_t cells_bda;
    uint bvh_node_count;
    uint group_count;
    uint meshlet_count;
    uint bvh_depth;
};

// Maximum uniform scale factor of a camera-relative model matrix
float modelMaxScale(float4x4 m) {
    float sx = length(float3(m[0][0], m[1][0], m[2][0]));
    float sy = length(float3(m[0][1], m[1][1], m[2][1]));
    float sz = length(float3(m[0][2], m[1][2], m[2][2]));
    return max(max(sx, sy), max(sz, 0.001));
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

// Stochastic per-pixel hash dither for pop-free Triangle Meshlet <-> 4×4×4 Sparse Voxel Brick LOD fade!
uint hashPixelLod(uint2 pixel, uint inst) {
    uint v = pixel.x * 0x1f123bb5u ^ pixel.y * 0x05491333u ^ (inst * 0x9e3779b9u);
    v ^= v >> 16u;
    v *= 0x7feb352du;
    v ^= v >> 15u;
    v *= 0x846ca68bu;
    return v ^ (v >> 16u);
}

bool coversLodDither(uint2 pixel, uint packed_fade, uint inst) {
    if (packed_fade == 0xFFFF0000u) return true;
    float lo = float(packed_fade & 0xFFFFu) / 65535.0;
    float hi = float(packed_fade >> 16u) / 65535.0;
    float s = (float(hashPixelLod(pixel, inst) & 0xFFFFu) + 0.5) / 65536.0;
    return s >= lo && s < hi;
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
// 5 clipmap levels × (8×8 = 64) virtual pages = 320 virtual pages, backed by
// 128 physical 128×128 pages in a 2048×1024 R32F Physical Shadow Page Pool!
// =============================================================================
static const uint VSM_LEVELS = 5u;
static const uint VSM_GRID_SIDE = 8u;
static const uint VSM_PAGE_TEXELS = 128u;
static const uint VSM_TOTAL_PAGES = 320u; // 5 * 8 * 8
static const uint VSM_POOL_CAPACITY = 256u;
static const uint VSM_POOL_TILES_X = 16u; // 16 * 128 = 2048 wide, 16 * 128 = 2048 tall

struct GpuVsmFrame {
    float4x4 world_to_sun;     // rows: light_right, light_up, light_toward_sky (world meters!)
    int4 levels[5];            // xy: abs integer page origin, z: asint(page_width_m), w: light_dir_hash
    uint4 limits;              // x: 8 (grid_side), y: 128 (page_texels), z: 128 (pool_cap), w: update_budget
    float4 view_center;        // xy: camera light-space XY (m), z: focus_near_sun_z, w: focus_far_sun_z
    float4 cascade_params;     // x: near_eye_dist, y: near_far, z: far_eye_dist, w: far_far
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
    local_page = int2(floor(pf));
    page_uv = frac(pf);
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

float3 evalCelestialSky(float3 dir, float3 sunDir, float3 moonDir, float hour, bool isSkyDome) {
    float3 d = normalize(dir);
    float up = saturate(d.y);
    float sunElev = sunDir.y;
    float dayT = smoothstep(-0.12, 0.25, sunElev);
    float twilight = exp(-pow((sunElev - 0.02) / 0.15, 2.0));

    float3 nightZenith = float3(0.015, 0.028, 0.075);
    float3 nightHorizon = float3(0.04, 0.07, 0.14);
    float3 dayZenith = float3(0.10, 0.28, 0.68);
    float3 dayHorizon = float3(0.55, 0.72, 0.92);
    float3 sunsetHorizon = float3(1.05, 0.44, 0.18);

    float3 zenith = lerp(nightZenith, dayZenith, dayT);
    float3 horizon = lerp(nightHorizon, dayHorizon, dayT);
    horizon = lerp(horizon, sunsetHorizon, twilight * 0.75);

    float3 sky = lerp(horizon, zenith, pow(up, 0.55));

    // Mie solar glow & crisp solar disc (disc only on background sky dome, never in horizon fog)
    float sunDot = max(dot(d, normalize(sunDir)), 0.0);
    float sunGlow = pow(sunDot, 10.0) * (0.28 + 0.55 * twilight) + (isSkyDome ? pow(sunDot, 256.0) * 3.5 : 0.0);
    float sunDisc = isSkyDome ? smoothstep(0.9994, 0.99985, sunDot) * 18.0 : 0.0;
    float3 sunCol = lerp(float3(1.0, 0.42, 0.14), float3(1.0, 0.94, 0.82), smoothstep(0.0, 0.35, sunElev));
    sky += sunCol * (sunGlow + sunDisc) * smoothstep(-0.08, 0.06, sunElev);

    // Opposite Moon glow & disc
    float moonDot = max(dot(d, normalize(moonDir)), 0.0);
    float moonVis = smoothstep(-0.04, 0.12, moonDir.y);
    float moonGlow = pow(moonDot, 18.0) * 0.18 + (isSkyDome ? pow(moonDot, 400.0) * 2.5 : 0.0);
    float moonDisc = isSkyDome ? smoothstep(0.9993, 0.99975, moonDot) * 6.0 : 0.0;
    sky += float3(0.62, 0.78, 1.0) * (moonGlow + moonDisc) * moonVis;

    // Subtle procedural starfield at night (background sky dome only, never aerial fog or IBL)
    if (isSkyDome && dayT < 0.55 && d.y > 0.05) {
        float3 cell = floor(d * 220.0);
        float h = frac(sin(dot(cell, float3(12.9898, 78.233, 37.719))) * 43758.5453);
        if (h > 0.9965) {
            float twinkle = 0.65 + 0.35 * sin(hour * 9.0 + h * 100.0);
            sky += float3(0.75, 0.85, 1.0) * ((1.0 - dayT * 1.8) * twinkle * 1.4);
        }
    }
    return sky;
}
