// Decoupled Virtual Texture Subsystem (`virtual_texture.slang`).
// Matches `GpuVtDescriptor` in `crates/engine-render-core/src/virtual_texture.rs`.
// Strictly isolates logical texture handles (`vt_id`) from physical bindless cache slots,
// providing analytic-gradient mip sampling (`SampleGrad`) + 8×8 subsampled SVT residency feedback!
import common;

static const uint VT_FLAG_SRGB            = 1u << 0;
static const uint VT_FLAG_NORMAL_MAP      = 1u << 1;
static const uint VT_FLAG_SURFACE_PALETTE = 1u << 2;
static const uint VT_FLAG_RESIDENT        = 1u << 3;

struct GpuVtDescriptor {
    uint physical_slot;
    uint width;
    uint height;
    uint mip_levels;
    uint vt_page_base;
    uint tile_grid_x;
    uint tile_grid_y;
    uint flags;
};

void emitSvtFeedback(GpuVtDescriptor d, float2 uv, float2 ddx_uv, float2 ddy_uv, uint64_t feedback_bda, uint2 px) {
    if (feedback_bda == 0 || ((px.x | px.y) & 7u) != 0u) return;
    float2 tex_sz = float2(max(d.width, 1u), max(d.height, 1u));
    float2 duv = max(abs(ddx_uv), abs(ddy_uv)) * tex_sz;
    uint max_mip = max(d.mip_levels, 1u) - 1u;
    uint req_mip = clamp(uint(floor(log2(max(max(duv.x, duv.y), 1.0)))), 0u, min(max_mip, 7u));
    uint2 tile = uint2(frac(uv) * 4.0) & 3u;
    uint tile_key = ((d.vt_page_base & 0x3FFu) << 10u) | ((req_mip & 7u) << 4u) | (tile.y << 2u) | tile.x;
    uint* fb = (uint*)feedback_bda;
    uint prev = 0;
    InterlockedAdd(fb[10], 1u, prev);
    fb[12u + (prev & 15u)] = tile_key;
}

float4 vtSampleGrad(
    uint64_t vt_table_bda,
    uint vt_id,
    float2 uv,
    float2 ddx_uv,
    float2 ddy_uv,
    uint64_t feedback_bda,
    uint2 px
) {
    if (vt_id == 0xFFFFFFFFu || vt_table_bda == 0) return float4(1.0, 1.0, 1.0, 1.0);
    GpuVtDescriptor d = ((GpuVtDescriptor*)vt_table_bda)[vt_id];
    if (d.physical_slot == 0xFFFFFFFFu) return float4(1.0, 1.0, 1.0, 1.0);
    emitSvtFeedback(d, uv, ddx_uv, ddy_uv, feedback_bda, px);
    return gTextures[NonUniformResourceIndex(d.physical_slot)].SampleGrad(gSamplers[0], uv, ddx_uv, ddy_uv);
}

float vtSampleAlpha(uint64_t vt_table_bda, uint vt_id, float2 uv) {
    if (vt_id == 0xFFFFFFFFu || vt_table_bda == 0) return 1.0;
    GpuVtDescriptor d = ((GpuVtDescriptor*)vt_table_bda)[vt_id];
    if (d.physical_slot == 0xFFFFFFFFu) return 1.0;
    return gTextures[NonUniformResourceIndex(d.physical_slot)].SampleLevel(gSamplers[0], uv, 0.0).a;
}

void vtLoadPalette(uint64_t vt_table_bda, uint vt_id, int swatch, out float3 out_albedo, out float2 out_rm) {
    out_albedo = float3(1.0, 1.0, 1.0);
    out_rm = float2(0.7, 0.0);
    if (vt_id == 0xFFFFFFFFu || vt_table_bda == 0) return;
    GpuVtDescriptor d = ((GpuVtDescriptor*)vt_table_bda)[vt_id];
    if (d.physical_slot == 0xFFFFFFFFu) return;
    int s = clamp(swatch, 0, 7);
    float4 p_col = gTextures[NonUniformResourceIndex(d.physical_slot)].Load(int3(s, 0, 0));
    float4 p_rm  = gTextures[NonUniformResourceIndex(d.physical_slot)].Load(int3(s, 1, 0));
    out_albedo = srgbToLinear(p_col.rgb);
    out_rm = float2(clamp(p_rm.g, 0.06, 0.98), saturate(p_rm.b));
}

float3 vtSampleTriplanarGrad(
    uint64_t vt_table_bda,
    uint vt_id,
    float3 wp,
    float3 ddx_wp,
    float3 ddy_wp,
    float3 wts,
    float scale
) {
    if (vt_id == 0xFFFFFFFFu || vt_table_bda == 0) return float3(0.5, 0.5, 0.5);
    GpuVtDescriptor d = ((GpuVtDescriptor*)vt_table_bda)[vt_id];
    if (d.physical_slot == 0xFFFFFFFFu) return float3(0.5, 0.5, 0.5);
    Texture2D<float4> tex = gTextures[NonUniformResourceIndex(d.physical_slot)];
    float3 cx = srgbToLinear(tex.SampleGrad(gSamplers[0], wp.zy * scale, ddx_wp.zy * scale, ddy_wp.zy * scale).rgb);
    float3 cy = srgbToLinear(tex.SampleGrad(gSamplers[0], wp.xz * scale, ddx_wp.xz * scale, ddy_wp.xz * scale).rgb);
    float3 cz = srgbToLinear(tex.SampleGrad(gSamplers[0], wp.xy * scale, ddx_wp.xy * scale, ddy_wp.xy * scale).rgb);
    return cx * wts.x + cy * wts.y + cz * wts.z;
}

float3 vtSampleTriplanarNormalGrad(
    uint64_t vt_table_bda,
    uint vt_id,
    float3 wp,
    float3 ddx_wp,
    float3 ddy_wp,
    float3 wn,
    float3 wts,
    float scale,
    float strength
) {
    if (vt_id == 0xFFFFFFFFu || vt_table_bda == 0) return wn;
    GpuVtDescriptor d = ((GpuVtDescriptor*)vt_table_bda)[vt_id];
    if (d.physical_slot == 0xFFFFFFFFu) return wn;
    Texture2D<float4> tex = gTextures[NonUniformResourceIndex(d.physical_slot)];
    float3 nx = tex.SampleGrad(gSamplers[0], wp.zy * scale, ddx_wp.zy * scale, ddy_wp.zy * scale).xyz * 2.0 - 1.0;
    float3 ny = tex.SampleGrad(gSamplers[0], wp.xz * scale, ddx_wp.xz * scale, ddy_wp.xz * scale).xyz * 2.0 - 1.0;
    float3 nz = tex.SampleGrad(gSamplers[0], wp.xy * scale, ddx_wp.xy * scale, ddy_wp.xy * scale).xyz * 2.0 - 1.0;
    nx.xy *= strength; ny.xy *= strength; nz.xy *= strength;
    float3 wx = float3(nx.z * sign(wn.x), nx.y + wn.y, nx.x + wn.z);
    float3 wy = float3(ny.x + wn.x, ny.z * sign(wn.y), ny.y + wn.z);
    float3 wz = float3(nz.x + wn.x, nz.y + wn.y, nz.z * sign(wn.z));
    return normalize(wx * wts.x + wy * wts.y + wz * wts.z);
}
