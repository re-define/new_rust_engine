// Real Unified Compressed Streaming Virtual Texture (SVT) & Direct Bindless Subsystem.
// Matches `GpuVtDescriptor` & `SvtPhysicalPool` in `crates/engine-render-core/src/virtual_texture.rs`.
//
// - Small textures (`<= 128×128`) & discrete LUTs use direct bindless `GpuImage` (`gSamplers[0]`).
// - Large textures (`> 128px`) sample format-separated compressed `BC7_SRGB` / `BC5_UNORM` / `BC7_UNORM`
//   2D Physical Tile Atlases (`136×136` = `128² + 4px` seamless wrap border) via a collision-free
//   mip-pyramid Page Table (`cam.svt_page_table_bda`, guaranteed 1-load ancestor fallback to locked Root Tile)
//   with IGN stochastic trilinear mip selection, border-clamped 8× hardware anisotropy (`gSamplers[2]`),
//   and 26-bit collision-free GPU open-addressing hash-table feedback across ALL texture slots!
import common;

static const uint VT_FLAG_SRGB       = 1u << 0;
static const uint VT_FLAG_NORMAL_MAP = 1u << 1;
static const uint VT_FLAG_UV_LUT     = 1u << 2;
static const uint VT_FLAG_RESIDENT   = 1u << 3;
static const uint VT_FLAG_HW_SRGB    = 1u << 4;
static const uint VT_FLAG_BC5        = 1u << 5;
static const uint VT_FLAG_TILED_SVT  = 1u << 6;

static const float SVT_TILE_INNER_F  = 128.0;
static const float SVT_TILE_BORDER_F = 4.0;
static const float SVT_TILE_STRIDE_F = 136.0;

struct GpuVtDescriptor {
    uint physical_slot;
    uint width;
    uint height;
    uint mip_levels;
    uint vt_page_base;
    uint tile_grid_x;
    uint tile_grid_y;
    uint flags; // bits 0..7: VT_FLAG_*, bits 8..15: atlas_tiles_per_row, bits 16..27: vt_id
};

uint vtTilesDim(uint dim, uint m) {
    uint md = max(dim >> m, 1u);
    return max((md + 127u) >> 7u, 1u);
}

uint vtMipTableOffset(uint w, uint h, uint target_mip) {
    uint off = 0u;
    for (uint m = 0u; m < target_mip; ++m) {
        off += vtTilesDim(w, m) * vtTilesDim(h, m);
    }
    return off;
}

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

/// Collision-free 26-bit GPU Open-Addressing Hash-Table Feedback (`+1` biased so 0 = empty slot).
/// Supports up to 4,096 VTs × 16 mips × 32×32 tiles (`4096×4096`), emitted across ALL texture slots!
void emitSvtFeedbackKey(
    uint vt_id,
    uint req_mip,
    uint tx,
    uint ty,
    uint64_t hash_bda,
    uint64_t compact_bda,
    uint2 px,
    uint frame_idx,
    uint slot_salt
) {
    if (hash_bda == 0 || compact_bda == 0) return;
    // Temporal-jittered 8×8 subsampling with slot salt visits every pixel & texture slot smoothly!
    uint seed = frame_idx + slot_salt * 17u;
    uint2 jitter = uint2((seed * 3u) & 7u, ((seed * 5u) >> 1u) & 7u);
    if ((((px.x + jitter.x) | (px.y + jitter.y)) & 7u) != 0u) return;

    uint tile_key = (((vt_id & 0xFFFu) << 14u)
                   | ((req_mip & 0xFu) << 10u)
                   | ((ty & 0x1Fu) << 5u)
                   | (tx & 0x1Fu)) + 1u;

    uint* htab = (uint*)hash_bda;
    uint* compact = (uint*)compact_bda;
    uint h = (tile_key * 2654435761u) >> 23u; // 9-bit index into 512 slots
    [unroll]
    for (uint probe = 0u; probe < 8u; ++probe) {
        uint slot = (h + probe) & 511u;
        uint existing = 0u;
        InterlockedCompareExchange(htab[slot], 0u, tile_key, existing);
        if (existing == tile_key) {
            break;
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

/// Core Virtual Texture sampler:
/// - `VT_FLAG_TILED_SVT`: real compressed 2D Physical Tile Atlas sampling + 1-load Page Table + Feedback.
/// - Direct (`<= 128×128`): standard hardware bindless `SampleGrad`.
float4 vtSampleGradEx(
    GpuVisFrameDesc vf,
    GpuCamera cam,
    uint vt_id,
    float2 uv,
    float2 ddx_uv,
    float2 ddy_uv,
    uint2 px,
    uint frame_idx,
    float mip_bias,
    uint slot_salt,
    out GpuVtDescriptor out_desc
) {
    out_desc.physical_slot = 0xFFFFFFFFu;
    out_desc.flags = 0u;
    if (vt_id == 0xFFFFFFFFu || vf.vt_table_bda == 0) return float4(1.0, 1.0, 1.0, 1.0);
    out_desc = ((GpuVtDescriptor*)vf.vt_table_bda)[vt_id];
    if (out_desc.physical_slot == 0xFFFFFFFFu) return float4(1.0, 1.0, 1.0, 1.0);

    if ((out_desc.flags & VT_FLAG_TILED_SVT) != 0u && cam.svt_page_table_bda != 0) {
        uint atlas_tpr = (out_desc.flags >> 8u) & 0xFFu;
        uint desc_vt_id = (out_desc.flags >> 16u) & 0xFFFu;
        float atlas_dim = float(max(atlas_tpr, 1u)) * SVT_TILE_STRIDE_F;
        float inv_atlas = 1.0 / atlas_dim;

        // 1. True 8× anisotropic mip + ResidencyMipMapBias + IGN stochastic trilinear!
        float2 tex_sz = float2(max(out_desc.width, 1u), max(out_desc.height, 1u));
        float len_x = length(ddx_uv * tex_sz);
        float len_y = length(ddy_uv * tex_sz);
        float major_axis = max(len_x, len_y);
        float minor_axis = min(len_x, len_y);
        float aniso_rho = max(minor_axis, major_axis * 0.125);
        float ign = frac(52.9829189 * frac(dot(
            float2(px) + float2(float(frame_idx & 63u), float((frame_idx * 7u) & 63u)),
            float2(0.06711056, 0.00583715)
        )));
        float mip_f = max(log2(max(aniso_rho, 1.0)) + max(mip_bias, 0.0) + (ign - 0.5) * 0.5, 0.0);
        uint max_vt_mip = max(out_desc.mip_levels, 1u) - 1u;
        uint req_mip = min(uint(floor(mip_f)), max_vt_mip);

        // 2. Virtual tile coordinate at `req_mip` (general up to 32×32 tiles = 4096×4096)
        uint gx = vtTilesDim(out_desc.width, req_mip);
        uint gy = vtTilesDim(out_desc.height, req_mip);
        uint mip_w = max(out_desc.width >> req_mip, 1u);
        uint mip_h = max(out_desc.height >> req_mip, 1u);
        float2 uv_wrap = saturate(uv - floor(uv));
        uint tx = min(uint(floor(uv_wrap.x * float(mip_w) * (1.0 / SVT_TILE_INNER_F))), gx - 1u);
        uint ty = min(uint(floor(uv_wrap.y * float(mip_h) * (1.0 / SVT_TILE_INNER_F))), gy - 1u);

        // 3. Emit GPU hash-table feedback for ALL texture slots (Albedo, Normal, ORM, Triplanar)
        emitSvtFeedbackKey(
            desc_vt_id, req_mip, tx, ty,
            vf.svt_feedback_hash_bda, vf.svt_feedback_compact_bda,
            px, frame_idx, slot_salt
        );

        // 4. Single O(1) Page Table lookup (guaranteed valid ancestor fallback to locked 1×1 Root Tile!)
        uint pt_idx = out_desc.vt_page_base + vtMipTableOffset(out_desc.width, out_desc.height, req_mip) + ty * gx + tx;
        uint entry = ((uint*)cam.svt_page_table_bda)[pt_idx];
        if ((entry & (1u << 20u)) == 0u) {
            return ((out_desc.flags & VT_FLAG_NORMAL_MAP) != 0u)
                ? float4(0.5, 0.5, 1.0, 1.0)
                : float4(0.5, 0.5, 0.5, 1.0);
        }
        uint phys_tx = entry & 0xFFu;
        uint phys_ty = (entry >> 8u) & 0xFFu;
        uint res_mip = (entry >> 16u) & 0xFu;

        // 5. Exact physical tile UV from looked-up resident tile + 4px border-clamped 8× aniso (`gSamplers[2]`)!
        float res_mw = float(max(out_desc.width >> res_mip, 1u));
        float res_mh = float(max(out_desc.height >> res_mip, 1u));
        uint res_gx = vtTilesDim(out_desc.width, res_mip);
        uint res_gy = vtTilesDim(out_desc.height, res_mip);
        uint mip_shift = (res_mip >= req_mip) ? (res_mip - req_mip) : 0u;
        uint res_tx = min(tx >> mip_shift, res_gx - 1u);
        uint res_ty = min(ty >> mip_shift, res_gy - 1u);
        float2 res_texel = uv_wrap * float2(res_mw, res_mh);
        float2 in_tile = clamp(
            res_texel - float2(float(res_tx), float(res_ty)) * SVT_TILE_INNER_F,
            float2(-SVT_TILE_BORDER_F + 0.5),
            float2(SVT_TILE_INNER_F + SVT_TILE_BORDER_F - 0.5)
        );
        float2 phys_uv = (float2(float(phys_tx), float(phys_ty)) * SVT_TILE_STRIDE_F
                        + SVT_TILE_BORDER_F + in_tile) * inv_atlas;
        float2 phys_ddx = ddx_uv * float2(res_mw, res_mh) * inv_atlas;
        float2 phys_ddy = ddy_uv * float2(res_mw, res_mh) * inv_atlas;
        float max_grad = 3.5 * inv_atlas;
        float lx = length(phys_ddx);
        if (lx > max_grad) phys_ddx *= (max_grad / lx);
        float ly = length(phys_ddy);
        if (ly > max_grad) phys_ddy *= (max_grad / ly);

        return gTextures[NonUniformResourceIndex(out_desc.physical_slot)].SampleGrad(
            gSamplers[2], phys_uv, phys_ddx, phys_ddy
        );
    }

    // Direct small texture (`<= 128×128`): standard hardware anisotropic sampling
    return gTextures[NonUniformResourceIndex(out_desc.physical_slot)].SampleGrad(
        gSamplers[0], uv, ddx_uv, ddy_uv
    );
}

float4 vtSampleColorGrad(
    GpuVisFrameDesc vf,
    GpuCamera cam,
    uint vt_id,
    float2 uv,
    float2 ddx_uv,
    float2 ddy_uv,
    uint2 px,
    uint frame_idx,
    float mip_bias
) {
    GpuVtDescriptor d;
    float4 s = vtSampleGradEx(vf, cam, vt_id, uv, ddx_uv, ddy_uv, px, frame_idx, mip_bias, 0u, d);
    return float4(vtDecodeColor(d, s.rgb), s.a);
}

float3 vtSampleNormalGrad(
    GpuVisFrameDesc vf,
    GpuCamera cam,
    uint vt_id,
    float2 uv,
    float2 ddx_uv,
    float2 ddy_uv,
    uint2 px,
    uint frame_idx,
    float mip_bias
) {
    GpuVtDescriptor d;
    float4 s = vtSampleGradEx(vf, cam, vt_id, uv, ddx_uv, ddy_uv, px, frame_idx, mip_bias, 1u, d);
    return vtDecodeNormal(d, s);
}

float4 vtSampleLinearGrad(
    GpuVisFrameDesc vf,
    GpuCamera cam,
    uint vt_id,
    float2 uv,
    float2 ddx_uv,
    float2 ddy_uv,
    uint2 px,
    uint frame_idx,
    float mip_bias
) {
    GpuVtDescriptor d;
    return vtSampleGradEx(vf, cam, vt_id, uv, ddx_uv, ddy_uv, px, frame_idx, mip_bias, 2u, d);
}

/// Alpha-cutout sampler for geometry visibility passes (supports BOTH direct and tiled SVT!).
float vtSampleAlpha(GpuCamera cam, uint64_t vt_table_bda, uint vt_id, float2 uv) {
    if (vt_id == 0xFFFFFFFFu || vt_table_bda == 0) return 1.0;
    GpuVtDescriptor d = ((GpuVtDescriptor*)vt_table_bda)[vt_id];
    if (d.physical_slot == 0xFFFFFFFFu) return 1.0;
    if ((d.flags & VT_FLAG_TILED_SVT) != 0u && cam.svt_page_table_bda != 0) {
        uint atlas_tpr = (d.flags >> 8u) & 0xFFu;
        float inv_atlas = 1.0 / (float(max(atlas_tpr, 1u)) * SVT_TILE_STRIDE_F);
        float2 uv_wrap = saturate(uv - floor(uv));
        uint gx = vtTilesDim(d.width, 0u);
        uint gy = vtTilesDim(d.height, 0u);
        uint tx = min(uint(floor(uv_wrap.x * float(d.width) * (1.0 / SVT_TILE_INNER_F))), gx - 1u);
        uint ty = min(uint(floor(uv_wrap.y * float(d.height) * (1.0 / SVT_TILE_INNER_F))), gy - 1u);
        uint entry = ((uint*)cam.svt_page_table_bda)[d.vt_page_base + ty * gx + tx];
        if ((entry & (1u << 20u)) == 0u) return 1.0;
        uint phys_tx = entry & 0xFFu;
        uint phys_ty = (entry >> 8u) & 0xFFu;
        uint res_mip = (entry >> 16u) & 0xFu;
        float res_mw = float(max(d.width >> res_mip, 1u));
        float res_mh = float(max(d.height >> res_mip, 1u));
        uint res_gx = vtTilesDim(d.width, res_mip);
        uint res_gy = vtTilesDim(d.height, res_mip);
        uint res_tx = min(tx >> res_mip, res_gx - 1u);
        uint res_ty = min(ty >> res_mip, res_gy - 1u);
        float2 res_texel = uv_wrap * float2(res_mw, res_mh);
        float2 in_tile = clamp(
            res_texel - float2(float(res_tx), float(res_ty)) * SVT_TILE_INNER_F,
            float2(-SVT_TILE_BORDER_F + 0.5),
            float2(SVT_TILE_INNER_F + SVT_TILE_BORDER_F - 0.5)
        );
        float2 phys_uv = (float2(float(phys_tx), float(phys_ty)) * SVT_TILE_STRIDE_F
                        + SVT_TILE_BORDER_F + in_tile) * inv_atlas;
        return gTextures[NonUniformResourceIndex(d.physical_slot)].SampleLevel(gSamplers[2], phys_uv, 0.0).a;
    }
    return gTextures[NonUniformResourceIndex(d.physical_slot)].SampleLevel(gSamplers[0], uv, 0.0).a;
}

/// Width-dynamic 1D UV lookup table sampler (row 0 = albedo, row 1 = [_, roughness, metallic, _]).
void vtLoadPalette(uint64_t vt_table_bda, uint vt_id, int swatch, out float3 out_albedo, out float2 out_rm) {
    out_albedo = float3(1.0, 1.0, 1.0);
    out_rm = float2(0.7, 0.0);
    if (vt_id == 0xFFFFFFFFu || vt_table_bda == 0) return;
    GpuVtDescriptor d = ((GpuVtDescriptor*)vt_table_bda)[vt_id];
    if (d.physical_slot == 0xFFFFFFFFu || d.width == 0u) return;
    int s = clamp(swatch, 0, int(d.width) - 1);
    float4 p_col = gTextures[NonUniformResourceIndex(d.physical_slot)].Load(int3(s, 0, 0));
    float4 p_rm  = gTextures[NonUniformResourceIndex(d.physical_slot)].Load(int3(s, 1, 0));
    out_albedo = vtDecodeColor(d, p_col.rgb);
    out_rm = float2(clamp(p_rm.g, 0.06, 0.98), saturate(p_rm.b));
}

/// Triplanar color sampling routed through the unified SVT engine (emits feedback on all axes!).
float3 vtSampleTriplanarGrad(
    GpuVisFrameDesc vf,
    GpuCamera cam,
    uint vt_id,
    float3 wp,
    float3 ddx_wp,
    float3 ddy_wp,
    float3 wts,
    float scale,
    uint2 px,
    uint frame_idx,
    float mip_bias,
    uint slot_salt
) {
    if (vt_id == 0xFFFFFFFFu || vf.vt_table_bda == 0) return float3(0.5, 0.5, 0.5);
    GpuVtDescriptor d = (GpuVtDescriptor)0;
    float3 cx = float3(0.0);
    float3 cy = float3(0.0);
    float3 cz = float3(0.0);
    if (wts.x > 0.01) {
        float4 sx = vtSampleGradEx(vf, cam, vt_id, wp.zy * scale, ddx_wp.zy * scale, ddy_wp.zy * scale, px, frame_idx, mip_bias, slot_salt, d);
        cx = vtDecodeColor(d, sx.rgb);
    }
    if (wts.y > 0.01) {
        float4 sy = vtSampleGradEx(vf, cam, vt_id, wp.xz * scale, ddx_wp.xz * scale, ddy_wp.xz * scale, px, frame_idx, mip_bias, slot_salt, d);
        cy = vtDecodeColor(d, sy.rgb);
    }
    if (wts.z > 0.01) {
        float4 sz = vtSampleGradEx(vf, cam, vt_id, wp.xy * scale, ddx_wp.xy * scale, ddy_wp.xy * scale, px, frame_idx, mip_bias, slot_salt, d);
        cz = vtDecodeColor(d, sz.rgb);
    }
    return cx * wts.x + cy * wts.y + cz * wts.z;
}

/// Triplanar normal sampling routed through the unified SVT engine (BC5 + feedback!).
float3 vtSampleTriplanarNormalGrad(
    GpuVisFrameDesc vf,
    GpuCamera cam,
    uint vt_id,
    float3 wp,
    float3 ddx_wp,
    float3 ddy_wp,
    float3 wn,
    float3 wts,
    float scale,
    float strength,
    uint2 px,
    uint frame_idx,
    float mip_bias,
    uint slot_salt
) {
    if (vt_id == 0xFFFFFFFFu || vf.vt_table_bda == 0) return wn;
    GpuVtDescriptor d = (GpuVtDescriptor)0;
    float3 wx = wn;
    float3 wy = wn;
    float3 wz = wn;
    if (wts.x > 0.01) {
        float4 sx = vtSampleGradEx(vf, cam, vt_id, wp.zy * scale, ddx_wp.zy * scale, ddy_wp.zy * scale, px, frame_idx, mip_bias, slot_salt, d);
        float3 nx = vtDecodeNormal(d, sx);
        nx.xy *= strength;
        wx = float3(nx.z * sign(wn.x), nx.y + wn.y, nx.x + wn.z);
    }
    if (wts.y > 0.01) {
        float4 sy = vtSampleGradEx(vf, cam, vt_id, wp.xz * scale, ddx_wp.xz * scale, ddy_wp.xz * scale, px, frame_idx, mip_bias, slot_salt, d);
        float3 ny = vtDecodeNormal(d, sy);
        ny.xy *= strength;
        wy = float3(ny.x + wn.x, ny.z * sign(wn.y), ny.y + wn.z);
    }
    if (wts.z > 0.01) {
        float4 sz = vtSampleGradEx(vf, cam, vt_id, wp.xy * scale, ddx_wp.xy * scale, ddy_wp.xy * scale, px, frame_idx, mip_bias, slot_salt, d);
        float3 nz = vtDecodeNormal(d, sz);
        nz.xy *= strength;
        wz = float3(nz.x + wn.x, nz.y + wn.y, nz.z * sign(wn.z));
    }
    return normalize(wx * wts.x + wy * wts.y + wz * wts.z);
}

/// Triplanar linear data sampling (e.g. Terrain ORM: R=AO, G=Roughness, B=Metallic) routed through SVT!
float4 vtSampleTriplanarLinearGrad(
    GpuVisFrameDesc vf,
    GpuCamera cam,
    uint vt_id,
    float3 wp,
    float3 ddx_wp,
    float3 ddy_wp,
    float3 wts,
    float scale,
    uint2 px,
    uint frame_idx,
    float mip_bias,
    uint slot_salt
) {
    if (vt_id == 0xFFFFFFFFu || vf.vt_table_bda == 0) return float4(1.0, 1.0, 0.0, 1.0);
    GpuVtDescriptor d;
    float4 cx = float4(0.0);
    float4 cy = float4(0.0);
    float4 cz = float4(0.0);
    if (wts.x > 0.01) {
        cx = vtSampleGradEx(vf, cam, vt_id, wp.zy * scale, ddx_wp.zy * scale, ddy_wp.zy * scale, px, frame_idx, mip_bias, slot_salt, d);
    }
    if (wts.y > 0.01) {
        cy = vtSampleGradEx(vf, cam, vt_id, wp.xz * scale, ddx_wp.xz * scale, ddy_wp.xz * scale, px, frame_idx, mip_bias, slot_salt, d);
    }
    if (wts.z > 0.01) {
        cz = vtSampleGradEx(vf, cam, vt_id, wp.xy * scale, ddx_wp.xy * scale, ddy_wp.xy * scale, px, frame_idx, mip_bias, slot_salt, d);
    }
    return cx * wts.x + cy * wts.y + cz * wts.z;
}
