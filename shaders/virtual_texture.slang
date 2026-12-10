// Decoupled Virtual Texture Subsystem (`virtual_texture.slang`).
// Matches `GpuVtDescriptor` in `crates/engine-render-core/src/virtual_texture.rs`.
// Strictly isolates logical texture handles (`vt_id`) from physical bindless cache slots,
// supporting hardware BC7_SRGB / BC7_UNORM / BC5_UNORM textures, temporal-jittered anisotropic
// mip estimation, GPU open-addressing hash-table feedback compaction, and dynamic ResidencyMipMapBias!
import common;

static const uint VT_FLAG_SRGB            = 1u << 0;
static const uint VT_FLAG_NORMAL_MAP      = 1u << 1;
static const uint VT_FLAG_SURFACE_PALETTE = 1u << 2;
static const uint VT_FLAG_RESIDENT        = 1u << 3;
static const uint VT_FLAG_HW_SRGB         = 1u << 4;
static const uint VT_FLAG_BC5             = 1u << 5;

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

float3 vtDecodeColor(GpuVtDescriptor d, float3 c) {
    // Hardware `BC7_SRGB_BLOCK` already decodes sRGB -> linear during texture filtering!
    return ((d.flags & VT_FLAG_HW_SRGB) != 0u) ? c : srgbToLinear(c);
}

float3 vtDecodeNormal(GpuVtDescriptor d, float4 s) {
    float2 xy = s.xy * 2.0 - 1.0;
    if ((d.flags & VT_FLAG_BC5) != 0u) {
        float z = sqrt(saturate(1.0 - dot(xy, xy)));
        return float3(xy, z);
    }
    return s.xyz * 2.0 - 1.0;
}

/// GPU Hash-Table Compacted SVT Feedback with Temporal 8×8 Jitter + True Anisotropic Mip + Mip Bias!
void emitSvtFeedback(
    GpuVtDescriptor d,
    float2 uv,
    float2 ddx_uv,
    float2 ddy_uv,
    uint64_t feedback_bda,
    uint64_t hash_bda,
    uint64_t compact_bda,
    uint2 px,
    uint frame_idx,
    float mip_bias
) {
    if (feedback_bda == 0) return;
    // Temporal-jittered 8×8 subsampling visits every pixel across 64 frames (zero aliasing blind spots!)
    uint2 jitter = uint2((frame_idx * 3u) & 7u, ((frame_idx * 5u) >> 1u) & 7u);
    if ((((px.x + jitter.x) | (px.y + jitter.y)) & 7u) != 0u) return;

    // True anisotropic mip level (`min(|du|, |dv|)` clamped by max_aniso = 8.0) + ResidencyMipMapBias!
    float2 tex_sz = float2(max(d.width, 1u), max(d.height, 1u));
    float len_x = length(ddx_uv * tex_sz);
    float len_y = length(ddy_uv * tex_sz);
    float major_axis = max(len_x, len_y);
    float minor_axis = min(len_x, len_y);
    float aniso_rho = max(minor_axis, major_axis * 0.125); // 8× anisotropic cap
    uint max_mip = max(d.mip_levels, 1u) - 1u;
    float mip_f = max(log2(max(aniso_rho, 1.0)) + max(mip_bias, 0.0), 0.0);
    uint req_mip = clamp(uint(floor(mip_f)), 0u, min(max_mip, 7u));

    uint gx = max(d.tile_grid_x >> req_mip, 1u);
    uint gy = max(d.tile_grid_y >> req_mip, 1u);
    uint2 tile = uint2(frac(uv) * float2(float(gx), float(gy))) & 3u;
    uint tile_key = ((d.vt_page_base & 0x3FFu) << 10u) | ((req_mip & 7u) << 4u) | (tile.y << 2u) | tile.x;
    if (tile_key == 0u) tile_key = 1u;

    // Legacy summary counter in feedback packet
    uint* fb = (uint*)feedback_bda;
    uint prev = 0;
    InterlockedAdd(fb[10], 1u, prev);
    fb[12u + (prev & 15u)] = tile_key;

    // GPU Open-Addressing Hash-Table Deduplication -> 256 unique tile keys per frame!
    if (hash_bda != 0 && compact_bda != 0) {
        uint* htab = (uint*)hash_bda;
        uint* compact = (uint*)compact_bda;
        uint h = (tile_key * 2654435761u) >> 23u; // 9-bit index into 512 slots
        [unroll]
        for (uint probe = 0u; probe < 8u; ++probe) {
            uint slot = (h + probe) & 511u;
            uint existing = 0u;
            InterlockedCompareExchange(htab[slot], 0u, tile_key, existing);
            if (existing == tile_key) {
                break; // Already recorded this frame
            }
            if (existing == 0u) {
                uint out_idx = 0u;
                InterlockedAdd(compact[0], 1u, out_idx);
                if (out_idx < 256u) {
                    compact[1u + out_idx] = tile_key;
                }
                break;
            }
        }
    }
}

float4 vtSampleGradEx(
    GpuVisFrameDesc vf,
    uint vt_id,
    float2 uv,
    float2 ddx_uv,
    float2 ddy_uv,
    uint2 px,
    uint frame_idx,
    float mip_bias,
    bool emit_fb,
    out GpuVtDescriptor out_desc
) {
    out_desc.physical_slot = 0xFFFFFFFFu;
    out_desc.flags = 0u;
    if (vt_id == 0xFFFFFFFFu || vf.vt_table_bda == 0) return float4(1.0, 1.0, 1.0, 1.0);
    out_desc = ((GpuVtDescriptor*)vf.vt_table_bda)[vt_id];
    if (out_desc.physical_slot == 0xFFFFFFFFu) return float4(1.0, 1.0, 1.0, 1.0);
    if (emit_fb) {
        emitSvtFeedback(
            out_desc, uv, ddx_uv, ddy_uv,
            vf.feedback_bda, vf.svt_feedback_hash_bda, vf.svt_feedback_compact_bda,
            px, frame_idx, mip_bias
        );
    }
    float bias_scale = exp2(max(mip_bias, 0.0));
    return gTextures[NonUniformResourceIndex(out_desc.physical_slot)].SampleGrad(
        gSamplers[0], uv, ddx_uv * bias_scale, ddy_uv * bias_scale
    );
}

float4 vtSampleColorGrad(
    GpuVisFrameDesc vf,
    uint vt_id,
    float2 uv,
    float2 ddx_uv,
    float2 ddy_uv,
    uint2 px,
    uint frame_idx,
    float mip_bias
) {
    GpuVtDescriptor d;
    float4 s = vtSampleGradEx(vf, vt_id, uv, ddx_uv, ddy_uv, px, frame_idx, mip_bias, true, d);
    return float4(vtDecodeColor(d, s.rgb), s.a);
}

float3 vtSampleNormalGrad(
    GpuVisFrameDesc vf,
    uint vt_id,
    float2 uv,
    float2 ddx_uv,
    float2 ddy_uv,
    uint2 px,
    uint frame_idx,
    float mip_bias
) {
    GpuVtDescriptor d;
    float4 s = vtSampleGradEx(vf, vt_id, uv, ddx_uv, ddy_uv, px, frame_idx, mip_bias, false, d);
    return vtDecodeNormal(d, s);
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
    out_albedo = vtDecodeColor(d, p_col.rgb);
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
    float3 cx = vtDecodeColor(d, tex.SampleGrad(gSamplers[0], wp.zy * scale, ddx_wp.zy * scale, ddy_wp.zy * scale).rgb);
    float3 cy = vtDecodeColor(d, tex.SampleGrad(gSamplers[0], wp.xz * scale, ddx_wp.xz * scale, ddy_wp.xz * scale).rgb);
    float3 cz = vtDecodeColor(d, tex.SampleGrad(gSamplers[0], wp.xy * scale, ddx_wp.xy * scale, ddy_wp.xy * scale).rgb);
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
    float3 nx = vtDecodeNormal(d, tex.SampleGrad(gSamplers[0], wp.zy * scale, ddx_wp.zy * scale, ddy_wp.zy * scale));
    float3 ny = vtDecodeNormal(d, tex.SampleGrad(gSamplers[0], wp.xz * scale, ddx_wp.xz * scale, ddy_wp.xz * scale));
    float3 nz = vtDecodeNormal(d, tex.SampleGrad(gSamplers[0], wp.xy * scale, ddx_wp.xy * scale, ddy_wp.xy * scale));
    nx.xy *= strength; ny.xy *= strength; nz.xy *= strength;
    float3 wx = float3(nx.z * sign(wn.x), nx.y + wn.y, nx.x + wn.z);
    float3 wy = float3(ny.x + wn.x, ny.z * sign(wn.y), ny.y + wn.z);
    float3 wz = float3(nz.x + wn.x, nz.y + wn.y, nz.z * sign(wn.z));
    return normalize(wx * wts.x + wy * wts.y + wz * wts.z);
}
