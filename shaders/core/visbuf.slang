// =============================================================================
// UE 5.7+ Per-Pixel Material Shading Binning, Canonical 64-Bit Visibility Buffer
// (`UVisBuffer64`), Slim 16 B/px GBuffer Packing, Octahedral Encoding & Morton Curve
// =============================================================================

struct GpuShadingBinMeta {
    uint pixel_count;          // Exact active pixel count belonging to this Shading Bin
    uint range_start;          // Exclusive prefix-sum start offset into flat `mat_pixel_list[]`
    uint scatter_cursor;       // Atomic scatter cursor during `material_bin_scatter`
    uint groups_per_row;       // X dimension of this bin's 2D indirect dispatch
};

// High 32 bits: asuint(reverse_z_depth) -> single InterlockedMax = Depth + Vis!
// Low  32 bits: vis_id:
//   kind 0b00: DAG Cluster Meshlet Triangle (pass:1, slot:22 [bit21 = SW micro-tri!], tri:7)
//   kind 0b01: 4×4×4 Voxel Brick Cell HW/SW (pass:1, soft:1, job:19, b:3, bit:6)
//   kind 0b10: Traditional wide primitive  (pass:1, visible slot:13, prim:16)
//   kind 0b11: Traditional direct hit      (GPUScene instance:17, prim:13)
static const uint VIS_KIND_DAG_TRI    = 0u;
static const uint VIS_KIND_BRICK      = 1u;
static const uint VIS_KIND_TRAD_TRI   = 2u;
static const uint VIS_KIND_DIRECT_TRI = 3u;
static const uint VIS_DAG_SOFT_BIT    = 0x200000u;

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
    // Carry the upper primitive bits into the segment slot. The draw list
    // stores those bits alongside the instance so material resolve can recover them.
    return (VIS_KIND_TRAD_TRI << 30u) | (pass_bit << 29u)
         | ((trad_vis_slot << VIS_INDEXED_PRIM_BITS) + prim_id);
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

// Slim 16 B/px Deferred GBuffer Packing (Octahedral Normal + SGGX Alpha + Vis64 WorldPos)
//   GBuf_Albedo (RGBA16F, 8B): .rgb = albedo/emissive, .a = float(shading) + saturate(metallic)*0.95
//   GBuf_Normal (RGBA16F, 8B): .xy  = octEncode(N),    .z = roughness, .w = -1 (sky) | 0 (tri) | sggx_alpha
float2 octSignNotZero(float2 v) {
    return float2((v.x >= 0.0) ? 1.0 : -1.0, (v.y >= 0.0) ? 1.0 : -1.0);
}

float2 octEncode(float3 n) {
    float3 v = n + float3(0.0, 1e-6, 0.0);
    float2 p = v.xy * rcp(max(abs(v.x) + abs(v.y) + abs(v.z), 1e-30));
    if (v.z < 0.0) {
        p = (1.0 - abs(p.yx)) * octSignNotZero(p);
    }
    return p;
}

float3 octDecode(float2 e) {
    float3 n = float3(e.x, e.y, 1.0 - abs(e.x) - abs(e.y));
    float t = max(-n.z, 0.0);
    n.xy += select(n.xy >= 0.0, -t, t);
    return normalize(n);
}

uint packDirection16(float3 n) {
    uint2 xy=uint2(round(saturate(octEncode(n)*0.5+0.5)*65535.0));
    return xy.x|(xy.y<<16);
}
float3 unpackDirection16(uint value) {
    return octDecode(float2(uint2(value,value>>16)&65535u)*(2.0/65535.0)-1.0);
}

uint packUnorm16x2(float2 v) {
    uint2 q = uint2(round(saturate(v) * 65535.0));
    return q.x | (q.y << 16);
}
float2 unpackUnorm16x2(uint w) {
    return float2(uint2(w, w >> 16) & 65535u) * (1.0 / 65535.0);
}

uint mixBits(uint v) {
    v ^= v >> 16u;
    v *= 0x7feb352du;
    v ^= v >> 15u;
    v *= 0x846ca68bu;
    return v ^ (v >> 16u);
}

uint packHalf2(float2 v) {
    return spirv_asm { result:$$uint = OpExtInst glsl450 PackHalf2x16 $v; };
}
float2 unpackHalf2(uint w) {
    return spirv_asm { result:$$float2 = OpExtInst glsl450 UnpackHalf2x16 $w; };
}

float3 unpackVertexNormal(uint packed) {
    float2 e = spirv_asm { result:$$float2 = OpExtInst glsl450 UnpackSnorm2x16 $packed; };
    return octDecode(e);
}

/// Sample Time-Sliced 4-Band Octahedral GGX Prefiltered SkyLight Env Map (`256×64` = 4 × `64×64` bands)!
float3 sampleSkyPrefilter(uint slot, float3 R, float roughness) {
    float2 oct_uv = octEncode(R) * 0.5 + 0.5;
    float2 clamped = clamp(oct_uv, float2(0.012), float2(0.988));
    float band_f = saturate(roughness) * 3.0;
    uint b0 = min(uint(floor(band_f)), 3u);
    uint b1 = min(b0 + 1u, 3u);
    float frac_b = band_f - float(b0);

    float2 uv0 = float2((float(b0) + clamped.x) * 0.25, clamped.y);
    float3 c0 = gTextures[slot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], uv0, 0).rgb;
    if (b0 == b1 || frac_b <= 1e-4) return c0;
    float2 uv1 = float2((float(b1) + clamped.x) * 0.25, clamped.y);
    float3 c1 = gTextures[slot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], uv1, 0).rgb;
    return lerp(c0, c1, frac_b);
}

float4 packGbufAlbedo(float3 albedo, uint shading, float metallic) {
    return float4(albedo, float(shading) + saturate(metallic) * 0.95);
}

void unpackGbufAlbedo(float4 raw, out float3 out_albedo, out uint out_shading, out float out_metallic) {
    out_albedo = raw.rgb;
    float a = max(raw.a, 0.0);
    out_shading = min(uint(floor(a)), MATERIAL_MODEL_COUNT - 1u);
    out_metallic = saturate(frac(a) / 0.95);
}

float4 packGbufNormal(float3 wn, float roughness, bool is_voxel_brick, float vox_ndf_alpha) {
    float w_tag = is_voxel_brick ? clamp(vox_ndf_alpha, 0.02, 0.98) : 0.0;
    return float4(octEncode(wn), clamp(roughness, 0.08, 0.99), w_tag);
}

// Negative half sentinel marks a pixel without a material surface.
bool hasGbufNormal(float4 raw) { return !(raw.w < -0.5); }

bool unpackGbufNormal(
    float4 raw,
    out float3 out_n,
    out float out_rough,
    out bool out_is_sggx,
    out float out_ndf_alpha
) {
    if (!hasGbufNormal(raw)) {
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

// =============================================================================
// Official UE 2D Morton / Z-Order Curve (`MortonCode.ush::MortonDecode`)
// Used by Per-Pixel Material Shading Binning for L1 VisBuffer & Texture locality!
// =============================================================================
uint compactBits1By1(uint x) {
    x &= 0x55555555u;
    x = (x ^ (x >> 1u)) & 0x33333333u;
    x = (x ^ (x >> 2u)) & 0x0F0F0F0Fu;
    x = (x ^ (x >> 4u)) & 0x00FF00FFu;
    x = (x ^ (x >> 8u)) & 0x0000FFFFu;
    return x;
}

// A single nibble serves binning and visible shadow tests. Class 7 is
// reserved so a sky word can never alias a material or a shadow caster.
uint shadingClass(uint bin,bool casts) {
    static_assert(MATERIAL_BIN_COUNT<=7, "The visibility nibble requires a reserved sky class");
    return bin|(casts?8u:0u);
}
uint shadingBin(uint code) {return code&7u;}
bool shadowCaster(uint code) {return (code&8u)!=0 && shadingBin(code)<MATERIAL_BIN_COUNT;}
uint tileMorton(uint2 px) {
    uint2 v=px&7u;
    v=(v|(v<<2u))&0x13u;
    v=(v|(v<<1u))&0x15u;
    return v.x|(v.y<<1u);
}
uint shadingAt(uint64_t mask,uint2 size,uint2 px) {
    uint tile=(px.y>>3)*((size.x+7u)>>3)+(px.x>>3);
    uint lane=tileMorton(px);
    return (((uint*)mask)[tile*8u+(lane>>3u)]>>((lane&7u)*4u))&15u;
}

uint2 decodeMorton2D(uint idx) {
    return uint2(compactBits1By1(idx), compactBits1By1(idx >> 1u));
}
