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
    float half_pages = float(f.limits.x) * 0.5;
    float edge = half_pages - 0.75;
    [unroll]
    for (uint l = 0u; l + 1u < VSM_LEVELS; ++l) {
        float pw = max(vsmPageWidth(f, l), 1.0);
        // Measure distance from the actual integer-snapped clipmap center `(levels[l].xy + 4) * pw`
        // so all 4 clipmap edges always keep a symmetric >= 0.75-page SMRT margin.
        float2 clip_center = (float2(f.levels[l].xy) + half_pages) * pw;
        float2 d = abs(light_xy - clip_center);
        if (max(d.x, d.y) < edge * pw) return l;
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

bool vsmDynamic(GpuDrawInstance inst) {
    return instHasPrevModel(inst) ||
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

bool vsmResolveDirtyTexel(VsmRaster raster, uint view, uint2 pixel, out uint out_index) {
    uint level = view & 0xffu;
    bool dynamic = (view & VSM_DYNAMIC) != 0u;
    uint2 page = pixel / VSM_PAGE_TEXELS;
    uint id = level * 64u + page.y * VSM_GRID_SIDE + page.x;
    uint entry = ((uint*)raster.mapping)[id];
    if ((entry & (dynamic ? VSM_WRITE_DYNAMIC : VSM_WRITE_STATIC)) == 0u) {
        out_index = 0u;
        return false;
    }
    out_index = vsmDepthIndex((entry & 0xffffu) - 1u, pixel) + (dynamic ? VSM_LAYER_TEXELS : 0u);
    return true;
}

uint vsmDepthKey(VsmRaster raster, float reverseZ) {
    float z = (reverseZ - 0.5) * 4096.0 + ((GpuVsmFrame*)raster.frame)->view_center.z;
    // Monotone float -> uint (including negative heights). Zero is reserved for empty.
    uint bits = asuint(z);
    return bits ^ ((bits & 0x80000000u) != 0u ? 0xffffffffu : 0x80000000u);
}

void writeVsmDepthAt(VsmRaster raster, uint index, float reverseZ) {
    uint key = vsmDepthKey(raster, reverseZ);
    uint* dst = &((uint*)raster.depth)[index];
    // Relaxed early-Z pre-check eliminates ~70%+ of contended global InterlockedMax atomics!
    if (*dst < key) InterlockedMax(*dst, key);
}

void writeVsmDepth(VsmRaster raster, uint view, uint2 pixel, float reverseZ) {
    uint index;
    if (!vsmResolveDirtyTexel(raster, view, pixel, index)) return;
    writeVsmDepthAt(raster, index, reverseZ);
}

// Compact 64-bit rectangle in the current clipmap. Both the culler and
// cache invalidation use the same light-space axes and page origins.
uint64_t vsmCoverage(GpuVsmFrame f, uint level, float2 xy, float2 radius) {
    float pw = vsmPageWidth(f, level);
    int2 lo = max(int2(floor((xy - radius) / pw)) - f.levels[level].xy, int2(0));
    int2 hi = min(int2(floor((xy + radius) / pw)) - f.levels[level].xy, int2(7));
    if (any(lo > hi)) return 0ull;
    uint64_t columns = uint64_t((2u << uint(hi.x)) - (1u << uint(lo.x))) * 0x0101010101010101ull;
    return columns & (0xffffffffffffffffull << (8 * lo.y)) & (0xffffffffffffffffull >> (8 * (7 - hi.y)));
}
