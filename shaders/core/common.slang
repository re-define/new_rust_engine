#include "engine_layout.slang"
#include "engine_structs.slang"

static const uint LG_TOTAL_CLUSTERS = LG_DIM_X * LG_DIM_Y * LG_DIM_Z;
static const uint LG_GLOBAL_OFFSET = LG_TOTAL_CLUSTERS * LG_STRIDE;
static const float LG_Z_NEAR = 0.25;
static const float LG_Z_FAR = float(LG_FAR_METRES);

static const uint LG_PER_WORD = 32u / LG_INDEX_BITS;
uint localLightIndex(uint* grid, uint offset, uint rank) {
    uint word = grid[offset + 1u + rank / LG_PER_WORD];
    return (word >> ((rank % LG_PER_WORD) * LG_INDEX_BITS)) & (LG_MAX_LIGHTS - 1u);
}

uint lightGridOffset(float2 uv, float view_z) {
    uint2 dims = uint2(LG_DIM_X, LG_DIM_Y);
    uint2 xy = min(uint2(saturate(uv) * float2(dims)), dims - 1u);
    const float INV_LOG2_RANGE = 1.0 / log2(LG_Z_FAR / LG_Z_NEAR);
    float depth = (log2(max(view_z, LG_Z_NEAR)) - log2(LG_Z_NEAR)) * INV_LOG2_RANGE;
    uint z = min(uint(saturate(depth) * float(LG_DIM_Z)), LG_DIM_Z - 1u);
    return ((z * LG_DIM_Y + xy.y) * LG_DIM_X + xy.x) * LG_STRIDE;
}

// Shared bindless and device-address layouts used by the render passes.
// Descriptor Set 0 (global long-lived BindlessHeap):
//   binding 0: SampledImage2D[]
//   binding 1: StorageImage2D[] (RWTexture2D)
//   binding 2: SamplerState[]   (0=linear_repeat_aniso, 1=nearest_clamp, 2=linear_clamp_aniso_svt, 3=linear_clamp)

[[vk::binding(0, 0)]] Texture2D<float4> gTextures[];
[[vk::binding(1, 0)]] RWTexture2D<float4> gStorageImages[];
[[vk::binding(2, 0)]] SamplerState gSamplers[];

static const uint LIGHT_FLAG_MOVABLE = 4u;

// The light grid, proposal, direct BRDF and volume must agree on support.
uint lightKey(GpuLight l) {
    return uint(l.shape_params.w) >> 3;
}
bool lightIsMovable(GpuLight l) {
    return (uint(l.shape_params.w) & LIGHT_FLAG_MOVABLE) != 0u;
}
float3 localLightVector(GpuLight light, uint kind, float3 p) {
    float3 d = light.pos_and_range.xyz - p;
    if (kind == 5u) {
        float3 axis = light.dir_and_type.xyz;
        float halfLength = 0.5 * max(light.shape_params.y, 0.0);
        d -= axis * clamp(dot(axis,d), -halfLength, halfLength);
    }
    return d;
}

float lightRangeWindow(float distanceSquared, float range) {
    float t = distanceSquared / max(range * range, 0.01);
    float fade = saturate(1.0 - t * t);
    return fade * fade;
}

// Point and spot intensities are per steradian. Finite emitter radii
// bound the inverse-square term, while the range window goes smoothly to zero.
float localAttenuation(GpuLight l,uint kind,float d2) {
    float radius=max(l.shape_params.x,0.05);
    float scale=1.0;
    if(kind==3u){
        float area=max(l.shape_params.x*l.shape_params.y,0.001);
        scale=area;
        radius=max(0.5*sqrt(area),0.025);
    }
    if(kind==4u)scale=3.14159265*radius*radius;
    float win=lightRangeWindow(d2,l.pos_and_range.w);
    float d2_denom=(kind==5u)?(d2+0.25*max(l.shape_params.y,0.0)*sqrt(max(d2,0.0))):d2;
    return scale*win/max(d2_denom,radius*radius);
}

float lightAngularWeight(GpuLight light, uint kind, float3 toward) {
    float cosine = dot(-toward, light.dir_and_type.xyz);
    if (kind == 2u) {
        float outer = light.shape_params.z;
        float inner = max(light.shape_params.y, outer + 1e-5);
        float spot = smoothstep(outer, inner, cosine);
        if ((uint(light.shape_params.w) & 1u) != 0) {
            float radial = saturate((cosine - outer) / max(1.0 - outer, 1e-3));
            spot *= 0.72 + 0.28 * cos(radial * 9.424778);
        }
        return spot;
    }
    if ((kind == 3u || kind == 4u) && (uint(light.shape_params.w) & 1u) == 0)
        return cosine > 0.0 ? 1.0 : 0.0;
    return 1.0;
}

static const uint MAT_FLAG_DOUBLE_SIDED          = 1u << 0;
static const uint MAT_FLAG_TOP_COAT              = 1u << 1;
static const uint MAT_FLAG_VERTEX_PALETTE        = 1u << 2;
static const uint MAT_FLAG_TRIPLANAR_LAYERS      = 1u << 3;
static const uint MAT_FLAG_UV_LUT                = 1u << 4;
static const uint MAT_FLAG_COVERAGE_PAIR         = 1u << 5;
static const uint MAT_FLAG_BASE_SCALE            = 1u << 6;
static const uint MAT_FLAG_RVT_SAMPLE_SURFACE    = 1u << 7;
static const uint MAT_FLAG_RVT_SAMPLE_HEIGHT     = 1u << 8;
static const uint MAT_FLAG_RVT_WRITER            = 1u << 9;
static const uint MAT_FLAG_TESSELLATE_DISPLACE   = 1u << 10;
static const uint MAT_FLAG_TESSELLATE_PN         = 1u << 11;
static const uint MAT_FLAG_TESSELLATE_HEIGHT_MAP = 1u << 12;

static const uint RVT_VOL_FLAG_ACTIVE      = 1u << 0;
static const uint RVT_VOL_FLAG_HAS_SURFACE = 1u << 1;
static const uint RVT_VOL_FLAG_HAS_HEIGHT  = 1u << 2;

static const uint RVT_STAMP_SNOW_FOOTPRINT = 0u;
static const uint RVT_STAMP_COLOR_DECAL    = 1u;
static const uint RVT_STAMP_TRACK_GROOVE   = 2u;
static const uint RVT_STAMP_HEIGHT_SCULPT  = 3u;

static const uint ASSEMBLY_PART_NONE = 0xFFFFFFFFu;

// One unjittered pixel rank for both sides of a static HLOD boundary.
uint hlodMask(GpuDrawInstance inst) { return inst.flags_and_skin >> 24u; }
bool hlodCovers(uint mask, uint2 px) {
    if (mask == 0u) return true;
    uint gradient = (px.x * 4398u + px.y * 383u) & 65535u;
    uint rank = ((gradient * 6782u) >> 16u) & 127u;
    return (rank < (mask & 127u)) == ((mask & 128u) != 0u);
}

uint instFlags(GpuDrawInstance inst)          { return inst.flags_and_skin & 0xFFFFu; }
uint instSkinCount(GpuDrawInstance inst)      { return (inst.flags_and_skin >> 16u) & 0xFFu; }
uint instMeshIdx(GpuDrawInstance inst)        { return inst.mesh_and_material & 0xFFFFu; }
uint instMaterialIdx(GpuDrawInstance inst)    { return inst.mesh_and_material >> 16u; }
uint instPrevModelIdx(GpuDrawInstance inst)   { return inst.prev_model_and_group & 0xFFFFu; }
bool instHasPrevModel(GpuDrawInstance inst)   { return instPrevModelIdx(inst) != PREV_MODEL_NONE; }
uint instDrawGroup(GpuDrawInstance inst)      { return inst.prev_model_and_group >> 16u; }
uint instAssemblyOffset(GpuDrawInstance inst) { return inst.assembly_slice & 0xFFFFu; }
uint instAssemblyCount(GpuDrawInstance inst)  { return inst.assembly_slice >> 16u; }
bool instMotionInvalid(GpuDrawInstance inst)  { return (inst.flags_and_skin & INST_FLAG_MOTION_INVALID) != 0u; }

uint bvhChildCount(GpuBvhNode n)            { return n.child_count_and_level & 0xFFFFu; }
float4 bvhBoundsSphere(GpuBvhNode n)        { return float4(n.box_center, n.sphere_radius); }

float4 meshletBoundsSphere(GpuMeshlet m)    { return float4(m.box_center, m.sphere_radius); }
uint meshletVertexOffset(GpuMeshlet m)      { return m.vertex_off_and_cnt & 0xFFFFu; }
uint meshletVertexCount(GpuMeshlet m)       { return (m.vertex_off_and_cnt >> 16u) & 0xFFu; }
uint meshletBoneInfCount(GpuMeshlet m)      { return m.vertex_off_and_cnt >> 24u; }
uint meshletTriangleOffset(GpuMeshlet m)    { return m.tri_off_and_cnt & 0xFFFFu; }
uint meshletTriangleCount(GpuMeshlet m)     { return m.tri_off_and_cnt >> 16u; }
uint meshletBoneInfOffset(GpuMeshlet m)     { return m.bone_off_and_meta & 0xFFFFu; }
bool meshletIsRootCut(GpuMeshlet m)         { return ((m.bone_off_and_meta >> 16u) & 1u) != 0u; }

uint brickBoundsPacked(GpuVoxelBrick br)    { return br.bounds_and_meta & 0xFFFu; }
uint brickJointIdx(GpuVoxelBrick br)        { return (br.bounds_and_meta >> 12u) & 0xFFu; }

uint previousSkinOffset(GpuDrawInstance inst) {
    return inst.prev_skin_offset != 0xFFFFFFFFu ? inst.prev_skin_offset : inst.skin_offset;
}
bool hasSkinPalette(GpuDrawInstance inst, uint64_t matrices) {
    return inst.skin_offset != 0xFFFFFFFFu && matrices != 0 && instSkinCount(inst) > 0u;
}
struct IndirectDrawCmd {
    uint index_count;
    uint instance_count;
    uint first_index;
    int  vertex_offset;
    uint first_instance;
};

uint2 indexedDraw(uint64_t groups, GpuDrawInstance inst) {
    uint word = ((uint*)groups)[instDrawGroup(inst)];
    return uint2(word & 0xfffu, word >> 12u);
}

float4 unpackColorU8x4(uint packed) {
    return spirv_asm { result:$$float4 = OpExtInst glsl450 UnpackUnorm4x8 $packed; };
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

GpuMeshTableEntry instMesh(GpuDrawInstance inst, GpuCamera cam) {
    return ((GpuMeshTableEntry*)cam.mesh_table_bda)[instMeshIdx(inst)];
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
    uint pm_idx = instPrevModelIdx(inst);
    if (pm_idx != PREV_MODEL_NONE && cam.prev_models_bda != 0) {
        GpuPrevModel pm = ((GpuPrevModel*)cam.prev_models_bda)[pm_idx];
        return float4x4(pm.row0, pm.row1, pm.row2, float4(0.0, 0.0, 0.0, 1.0));
    }
    return instModelRel(inst, cam);
}

float3 instBoundsCenterRel(GpuDrawInstance inst, GpuCamera cam) {
    return inst.bounds_sphere.xyz - cam.scene_origin_delta.xyz;
}

// Slang `-fp-mode precise` does not decorate SPIR-V `OpMatrixTimesMatrix` /
// `OpVectorTimesMatrix` / `OpDot` with `NoContraction`, allowing GPU drivers to switch
// between FMUL+FADD and FFMA across pipeline variants or optimization tiers. Explicit
// `fma` locks all precise visibility/tessellation transforms to a single IEEE rounding.
float preciseDot4(float4 a, float4 b) {
    return fma(a.x, b.x, fma(a.y, b.y, fma(a.z, b.z, a.w * b.w)));
}

float4 preciseMul4(float4x4 m, float4 v) {
    return float4(
        preciseDot4(m[0], v),
        preciseDot4(m[1], v),
        preciseDot4(m[2], v),
        preciseDot4(m[3], v)
    );
}

float4x4 preciseMul4x4(float4x4 a, float4x4 b) {
    float4 c0 = float4(b[0][0], b[1][0], b[2][0], b[3][0]);
    float4 c1 = float4(b[0][1], b[1][1], b[2][1], b[3][1]);
    float4 c2 = float4(b[0][2], b[1][2], b[2][2], b[3][2]);
    float4 c3 = float4(b[0][3], b[1][3], b[2][3], b[3][3]);
    return float4x4(
        float4(preciseDot4(a[0], c0), preciseDot4(a[0], c1), preciseDot4(a[0], c2), preciseDot4(a[0], c3)),
        float4(preciseDot4(a[1], c0), preciseDot4(a[1], c1), preciseDot4(a[1], c2), preciseDot4(a[1], c3)),
        float4(preciseDot4(a[2], c0), preciseDot4(a[2], c1), preciseDot4(a[2], c2), preciseDot4(a[2], c3)),
        float4(preciseDot4(a[3], c0), preciseDot4(a[3], c1), preciseDot4(a[3], c2), preciseDot4(a[3], c3))
    );
}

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
        out_mat_idx = instMaterialIdx(inst);
        out_model = base_model;
        out_lod_model = base_model;
        return;
    }
    GpuAssemblyPart ap = ((GpuAssemblyPart*)cam.assembly_transforms_bda)[part_slot];
    out_mesh = ((GpuMeshTableEntry*)cam.mesh_table_bda)[ap.part_mesh_idx];
    out_mat_idx = ap.part_material_idx;
    float4x4 part_local = assemblyPartMat4(ap);
    out_lod_model = preciseMul4x4(base_model, part_local);

    uint skin_cnt = instSkinCount(inst);
    if (ap.parent_bone_idx != 0xFFFFFFFFu && hasSkinPalette(inst, skin_mats_bda)) {
        uint b = min(ap.parent_bone_idx, skin_cnt - 1u);
        float4x4 cur_bone = ((float4x4*)skin_mats_bda)[inst.skin_offset + b];
        out_model = preciseMul4x4(base_model, orthogonalizeMat4(preciseMul4x4(cur_bone, part_local)));
    } else {
        out_model = out_lod_model;
    }
}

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
        out_mat_idx = instMaterialIdx(inst);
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
    out_weights = unpackColorU8x4(sv.weights_u8x4);
}

static const uint SHADING_PBR     = 0u;
static const uint SHADING_TOON    = 1u;
static const uint SHADING_FOLIAGE = 2u;
static const uint SHADING_WATER   = 3u;
static const uint SHADING_EMITTER = 4u;
static const uint SHADING_TERRAIN = 5u;

static const uint DEPTH_BUCKET_COUNT = 64u;

float3x3 normalMatrix(float3x3 m) {
    float3 r0 = cross(m[1], m[2]);
    float det = dot(m[0], r0);
    if (abs(det) < 1e-20) return m;
    return float3x3(r0, cross(m[2], m[0]), cross(m[0], m[1])) * (det < 0.0 ? -1.0 : 1.0);
}

float3x3 invert3x3(float3x3 m) {
    float3 c0 = float3(m[0][0], m[1][0], m[2][0]);
    float3 c1 = float3(m[0][1], m[1][1], m[2][1]);
    float3 c2 = float3(m[0][2], m[1][2], m[2][2]);
    float3 r0 = cross(c1, c2);
    float3 r1 = cross(c2, c0);
    float3 r2 = cross(c0, c1);
    float det = dot(c0, r0);
    float inv_det = (abs(det) > 1e-30) ? (1.0 / det) : 0.0;
    return float3x3(r0 * inv_det, r1 * inv_det, r2 * inv_det);
}

float maxAxisScale(float4x4 m) {
    float3 c0 = float3(m[0][0], m[1][0], m[2][0]);
    float3 c1 = float3(m[0][1], m[1][1], m[2][1]);
    float3 c2 = float3(m[0][2], m[1][2], m[2][2]);
    return sqrt(max(dot(c0, c0), max(dot(c1, c1), dot(c2, c2))));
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

// Shared-exponent HDR encoding, one 32-bit word per RGB triplet.
uint packRadiance(float3 c,float rounding=0.5) {
    c = clamp(c,0.0,65408.0);
    float peak = max(c.r,max(c.g,c.b));
    uint e = uint(clamp(int(asuint(peak) >> 23) - 111,0,31));
    float scale = asfloat((151u-e)<<23); // 2^(24-e)
    uint3 rgb = uint3(min(c * scale + rounding,511.0));
    return rgb.x | rgb.y<<9 | rgb.z<<18 | e<<27;
}

float3 unpackRadiance(uint word) {
    uint3 rgb = uint3(word,word>>9,word>>18) & 511u;
    return float3(rgb) * asfloat(((word>>27)+103u)<<23);
}

#include "core/visbuf.slang"
#include "core/ndag_abi.slang"
#include "core/sggx.slang"
#include "core/vsm_abi.slang"
