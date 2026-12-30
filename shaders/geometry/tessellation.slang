// UE6-modeled Nanite Tessellation shared Slang module.
//
// Faithful implementation of:
// - `NaniteTessellation.ush`: 15-bit `EncodeBarycentrics` / `DecodeBarycentrics`,
//   `GetTessFactors`, `CalcDisplacementLowTessDistance`, `FTessellatedPatch` (816 regular
//   `<= 14` + 120 immediate `<= 8` lookup tables), `FSplitPatch` (16 B packed sub-patch).
// - `NaniteSplit.usf`: Nießner & Loop (2021) normal-cone `displaceBounds()`.
// - `NaniteRasterizationCommon.ush`: `evaluateTessDomain()` (RVT height displacement,
//   explicit-mip heightmap texture displacement, procedural relief, and crack-free Phong/PN smoothing).
// - `Barycentrics.ush`: 2-iteration normal-projection displaced barycentric inverse solver
//   and ray-plane screen-derivative recovery (`computeDisplacedBary`) requiring ZERO extra bits
//   in `VisBuffer64`!
import core.common;
import core.virtual_texture;
#include "core/noise.slang"

// =============================================================================
// 1. Exact 15-bit Fixed-Point Barycentric Encoding (`NaniteTessellation.ush:13-43`)
// =============================================================================
uint encodeBarycentrics(float3 b) {
    b = round(saturate(b) * float(TESS_BARYCENTRIC_MAX));
    if (b.x > max(b.y, b.z)) {
        b.x = float(TESS_BARYCENTRIC_MAX) - b.y - b.z;
    } else if (b.y > b.z) {
        b.y = float(TESS_BARYCENTRIC_MAX) - b.x - b.z;
    } else {
        b.z = float(TESS_BARYCENTRIC_MAX) - b.x - b.y;
    }
    return uint(max(b.x, 0.0)) | (uint(max(b.y, 0.0)) << 16u);
}

float3 decodeBarycentrics(uint encoded) {
    float inv = 1.0 / float(TESS_BARYCENTRIC_MAX);
    float3 b;
    b.x = float(encoded & 0xFFFFu) * inv;
    b.y = float(encoded >> 16u) * inv;
    b.z = 1.0 - b.x - b.y;
    return b;
}

// =============================================================================
// 2. 16-Byte `FSplitPatch` Header Packing (Pass Bit + 21-bit Cluster Slot + 7-bit Tri)
// =============================================================================
uint packPatchHeader(uint src_pass, uint cluster_slot, uint tri_idx) {
    return ((src_pass & 1u) << 28u)
         | ((cluster_slot & 0x1FFFFFu) << 7u)
         | (tri_idx & 0x7Fu);
}

void unpackPatchHeader(uint header, out uint src_pass, out uint cluster_slot, out uint tri_idx) {
    src_pass = (header >> 28u) & 1u;
    cluster_slot = (header >> 7u) & 0x1FFFFFu;
    tri_idx = header & 0x7Fu;
}

struct SplitPatch {
    uint   src_pass;
    uint   cluster_slot;
    uint   tri_idx;
    float3 bary[3];

    [mutating]
    void decode(uint4 encoded) {
        unpackPatchHeader(encoded.x, src_pass, cluster_slot, tri_idx);
        bary[0] = decodeBarycentrics(encoded.y);
        bary[1] = decodeBarycentrics(encoded.z);
        bary[2] = decodeBarycentrics(encoded.w);
    }

    float3 transformBary(float3 local_b) {
        return bary[0] * local_b.x + bary[1] * local_b.y + bary[2] * local_b.z;
    }
};

// =============================================================================
// 3. UE6 `FTessellatedPatch` Table Lookup (`NaniteTessellation.ush:133-218`)
// =============================================================================
struct TessellatedPatch {
    uint table_offset;
    uint pattern_verts_tris;

    [mutating]
    void initFromPattern(GpuCamera cam, uint in_pattern, bool immediate_table) {
        const uint stride = TESS_TABLE_PO2_SIZE * TESS_TABLE_PO2_SIZE * TESS_TABLE_PO2_SIZE;
        uint base_idx = (immediate_table ? stride : 0u) + (in_pattern & 0xFFFu);
        uint2 tmp = ((uint2*)cam.tess_offsets_bda)[base_idx];
        table_offset = tmp.x;
        pattern_verts_tris = in_pattern | tmp.y;
    }

    [mutating]
    void init(GpuCamera cam, float3 tess_factors, inout uint3 vert_data, bool immediate_table) {
        float max_limit = float(immediate_table ? TESS_TABLE_IMMEDIATE_SIZE : TESS_TABLE_SIZE);
        tess_factors = clamp(ceil(tess_factors), float3(1.0), float3(max_limit));

        float max_tf = max(tess_factors.x, max(tess_factors.y, tess_factors.z));

        // Rotate patch so tess_factors.x == max_tf (preserving winding).
        if (tess_factors.y == max_tf) {
            vert_data = vert_data.yzx;
            tess_factors = tess_factors.yzx;
        } else if (tess_factors.z == max_tf) {
            vert_data = vert_data.zxy;
            tess_factors = tess_factors.zxy;
        }

        // Enforce descending order `x >= y >= z`; track winding flip in bit 12 (`0x1000`).
        bool flip_winding = false;
        if (tess_factors.y < tess_factors.z) {
            vert_data.xy = vert_data.yx;
            tess_factors.yz = tess_factors.zy;
            flip_winding = true;
        }

        uint tx = uint(tess_factors.x) - 1u;
        uint ty = uint(tess_factors.y) - 1u;
        uint tz = uint(tess_factors.z) - 1u;
        uint pattern = tx
            + ty * TESS_TABLE_PO2_SIZE
            + tz * TESS_TABLE_PO2_SIZE * TESS_TABLE_PO2_SIZE;
        if (flip_winding) {
            pattern |= 0x1000u;
        }
        initFromPattern(cam, pattern, immediate_table);
    }

    uint getPattern()  { return pattern_verts_tris & 0x1FFFu; }
    uint getNumVerts() { return (pattern_verts_tris >> 13u) & 0x1FFu; }
    uint getNumTris()  { return pattern_verts_tris >> 22u; }

    float3 getVert(GpuCamera cam, uint vert_idx) {
        uint enc = ((uint*)cam.tess_verts_indices_bda)[table_offset + vert_idx];
        return decodeBarycentrics(enc);
    }

    uint3 getIndexes(GpuCamera cam, uint tri_idx) {
        uint packed = ((uint*)cam.tess_verts_indices_bda)[table_offset + getNumVerts() + tri_idx];
        uint3 vi = uint3(
            packed & 1023u,
            (packed >> 10u) & 1023u,
            (packed >> 20u) & 1023u
        );
        if ((pattern_verts_tris & 0x1000u) != 0u) {
            vi.yz = vi.zy;
        }
        return vi;
    }
};

// =============================================================================
// 4. Screen-Space Tessellation Factors & Fade Distance (`NaniteTessellation.ush:50-112`)
// =============================================================================
bool materialWantsTessellation(GpuMaterial mat) {
    return (mat.extra_slots.w & (MAT_FLAG_TESSELLATE_DISPLACE | MAT_FLAG_TESSELLATE_PN)) != 0u;
}

float calcDisplacementLowTessDistance(GpuCamera cam, GpuMaterial mat, float inst_scale) {
    float fade_px = mat.tess_params.z;
    if (fade_px <= 0.0) return 0.0;
    float max_disp = max(mat.displacement.x + mat.displacement.y * inst_scale, 0.02);
    return (max_disp * cameraFocalPixels(cam)) / fade_px;
}

/// View-space coordinates here use positive forward depth `view_pos.z = -mul(cam.view, wp).z`.
float3 getTessFactors(
    GpuCamera cam,
    float3 p_view[3],
    float low_tess_dist,
    float inv_dice_rate
) {
    bool is_ortho = cam.proj[3][3] >= 1.0;
    float near_z = max(cam.cull_limits.w, 0.05);
    float lod_scale = cameraFocalPixels(cam);

    float3 tf;
    [unroll]
    for (uint i = 0u; i < 3u; ++i) {
        uint i0 = i;
        uint i1 = (i + 1u) % 3u;
        float z0 = p_view[i0].z;
        float z1 = p_view[i1].z;
        // Strictly symmetric in (z0, z1) so shared edges stay bit-identical (zero cracks)
        // while preventing long edges grazing the near plane from over-splitting 10x.
        float edge_scale = is_ortho ? 1.0 : max(max(min(z0, z1), 0.35 * max(z0, z1)), near_z);
        float edge_len = length(p_view[i0] - p_view[i1]);
        bool distant = !is_ortho && low_tess_dist > 0.0 && edge_scale > low_tess_dist;
        float mult = distant ? 0.25 : 1.0;
        tf[i] = (edge_len / edge_scale) * lod_scale * inv_dice_rate * mult;
    }
    return tf;
}

float3 getSplitFactors(float3 tess_factors) {
    return tess_factors / float(TESS_TABLE_SIZE);
}

// =============================================================================
// 5. Nießner & Loop (2021) Normal-Cone Displaced Patch Bounds (`NaniteSplit.usf:22-38`)
// =============================================================================
void displaceBounds(
    float3 cone_center,
    float cone_cos,
    float disp_min,
    float disp_max,
    inout float3 bounds_min,
    inout float3 bounds_max
) {
    float3 A = cone_cos * abs(cone_center);
    float3 B = sqrt(saturate(1.0 - cone_cos * cone_cos) * saturate(1.0 - cone_center * cone_center));
    float3 cap_min = A - B;
    float3 cap_max = select(abs(cone_center) >= cone_cos, float3(1.0), A + B);

    float3 dmin3 = (disp_min > 0.0 ? cap_min : cap_max) * disp_min;
    float3 dmax3 = (disp_max > 0.0 ? cap_max : cap_min) * disp_max;

    bounds_min += select(cone_center >= 0.0, dmin3, -dmax3);
    bounds_max += select(cone_center >= 0.0, dmax3, -dmin3);
}

void materialDisplacementRange(
    GpuMaterial mat,
    float inst_scale,
    float max_edge_len,
    out float out_min,
    out float out_max
) {
    float inv_scale = rcp(max(inst_scale, 1e-4));
    float d_min = 0.0;
    float d_max = 0.0;
    uint flags = mat.extra_slots.w;

    if ((flags & (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_RVT_WRITER))
        == (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_RVT_WRITER))
    {
        float rvt_bound = max(mat.displacement.x, 0.35) * inv_scale;
        d_min -= rvt_bound;
        d_max += rvt_bound;
    }
    if ((flags & MAT_FLAG_TESSELLATE_HEIGHT_MAP) != 0u && mat.tess_params.x > 0.0) {
        float mag = mat.tess_params.x;
        float center = mat.tess_params.y;
        d_min += -center * mag;
        d_max += (1.0 - center) * mag;
    }
    if ((flags & MAT_FLAG_TESSELLATE_PN) != 0u && mat.tess_params.w > 0.0) {
        float pn_bound = 0.25 * max_edge_len * mat.tess_params.w;
        d_min -= pn_bound;
        d_max += pn_bound;
    }
    out_min = d_min;
    out_max = d_max;
}

// =============================================================================
// 6. Crack-Free Explicit-Mip Heightmap + Procedural Micro-Relief Sampling
// =============================================================================

/// Deterministic 3D ridge-stone procedural relief in `[0..1]` (100% seamless across UV seams!).
float proceduralMicroRelief3D(float3 p, float freq) {
    float3 q = p * freq;
    float n1 = 1.0 - abs(noise3_01(q) * 2.0 - 1.0);
    float n2 = 1.0 - abs(noise3_01(q * 2.13 + float3(11.3, 5.7, 19.1)) * 2.0 - 1.0);
    float n3 = noise3_01(q * 4.31 + float3(3.1, 27.9, 7.4));
    return saturate(n1 * n1 * 0.56 + n2 * n2 * 0.28 + n3 * 0.16);
}

/// Explicit-mip heightmap sampler supporting BOTH direct bindless textures AND tiled SVT atlases.
/// Uses uniform `mip_lod` (never triangle-varying gradients) so shared edges evaluate bit-identically!
float sampleDisplacementTextureUniform(
    GpuCamera cam,
    uint64_t vt_table_bda,
    uint disp_vt_id,
    float2 uv,
    float uniform_lod
) {
    if (disp_vt_id == 0xFFFFFFFFu || vt_table_bda == 0) return 0.5;
    GpuVtDescriptor d = ((GpuVtDescriptor*)vt_table_bda)[disp_vt_id];
    if (d.physical_slot == 0xFFFFFFFFu) return 0.5;

    if ((d.flags & VT_FLAG_TILED_SVT) != 0u && cam.svt_page_table_bda != 0) {
        uint atlas_tpr = (d.flags >> 8u) & 0xFFu;
        float inv_atlas = 1.0 / (float(max(atlas_tpr, 1u)) * SVT_TILE_STRIDE_F);
        uint max_mip = max(d.mip_levels, 1u) - 1u;
        uint req_mip = min(uint(max(floor(uniform_lod), 0.0)), max_mip);
        uint gx = vtTilesDim(d.width, req_mip);
        uint gy = vtTilesDim(d.height, req_mip);
        uint mip_w = max(d.width >> req_mip, 1u);
        uint mip_h = max(d.height >> req_mip, 1u);
        float2 uv_wrap = saturate(uv - floor(uv));
        // Snap wrapped UV seam `1.0 - eps -> 0.0` so both sides of a tiled seam read the
        // exact same physical tile & BC7 border block (zero displacement cracks across UV seams!).
        if (uv_wrap.x >= 1.0 - 1e-5) uv_wrap.x = 0.0;
        if (uv_wrap.y >= 1.0 - 1e-5) uv_wrap.y = 0.0;
        uint tx = min(uint(floor(uv_wrap.x * float(mip_w) * (1.0 / SVT_TILE_INNER_F))), gx - 1u);
        uint ty = min(uint(floor(uv_wrap.y * float(mip_h) * (1.0 / SVT_TILE_INNER_F))), gy - 1u);

        uint pt_idx = d.vt_page_base + vtMipTableOffset(d.width, d.height, req_mip) + ty * gx + tx;
        uint entry = ((uint*)cam.svt_page_table_bda)[pt_idx];
        if ((entry & (1u << 20u)) == 0u) {
            uint root_idx = d.vt_page_base + vtMipTableOffset(d.width, d.height, max_mip);
            entry = ((uint*)cam.svt_page_table_bda)[root_idx];
            req_mip = max_mip;
            tx = 0u;
            ty = 0u;
        }
        uint phys_tx = entry & 0xFFu;
        uint phys_ty = (entry >> 8u) & 0xFFu;
        uint res_mip = (entry >> 16u) & 0xFu;
        float res_mw = float(max(d.width >> res_mip, 1u));
        float res_mh = float(max(d.height >> res_mip, 1u));
        uint res_gx = vtTilesDim(d.width, res_mip);
        uint res_gy = vtTilesDim(d.height, res_mip);
        uint mip_shift = (res_mip >= req_mip) ? (res_mip - req_mip) : 0u;
        uint res_tx = min(tx >> mip_shift, res_gx - 1u);
        uint res_ty = min(ty >> mip_shift, res_gy - 1u);
        float2 in_tile = clamp(
            uv_wrap * float2(res_mw, res_mh) - float2(float(res_tx), float(res_ty)) * SVT_TILE_INNER_F,
            float2(-SVT_TILE_BORDER_F + 0.5),
            float2(SVT_TILE_INNER_F + SVT_TILE_BORDER_F - 0.5)
        );
        float2 phys_uv = (float2(float(phys_tx), float(phys_ty)) * SVT_TILE_STRIDE_F
                        + SVT_TILE_BORDER_F + in_tile) * inv_atlas;
        return gTextures[NonUniformResourceIndex(d.physical_slot)].SampleLevel(gSamplers[3], phys_uv, 0).r;
    }
    return gTextures[NonUniformResourceIndex(d.physical_slot)].SampleLevel(
        gSamplers[0], uv, max(uniform_lod, 0.0)
    ).r;
}

// =============================================================================
// 7. UE6 `EvaluateDomain` (`NaniteRasterizationCommon.ush:600-695`)
// =============================================================================
float4 evaluateTessDomain(
    GpuCamera cam,
    uint64_t vt_table_bda,
    GpuMaterial mat,
    float4x4 model,
    float4x4 mvp,
    float inst_scale,
    float low_tess_dist,
    float inv_dice_rate,
    float3 lp0, float3 lp1, float3 lp2,
    float3 ln0, float3 ln1, float3 ln2,
    float2 uv0, float2 uv1, float2 uv2,
    float3 bary
) {
    uint flags = mat.extra_slots.w;
    float3 p_local = lp0 * bary.x + lp1 * bary.y + lp2 * bary.z;
    // Linear normal matches UE6 `NANITE_TESSELLATION_NORMALIZE == 0` AND `Barycentrics.ush` inverse solver!
    float3 n_linear = ln0 * bary.x + ln1 * bary.y + ln2 * bary.z;
    float2 uv = uv0 * bary.x + uv1 * bary.y + uv2 * bary.z;

    // 1. Optional crack-free Phong / PN-Triangles curved surface smoothing
    if ((flags & MAT_FLAG_TESSELLATE_PN) != 0u && mat.tess_params.w > 0.0) {
        float3 p0_proj = p_local - dot(p_local - lp0, ln0) * ln0;
        float3 p1_proj = p_local - dot(p_local - lp1, ln1) * ln1;
        float3 p2_proj = p_local - dot(p_local - lp2, ln2) * ln2;
        float3 p_phong = p0_proj * bary.x + p1_proj * bary.y + p2_proj * bary.z;
        p_local = lerp(p_local, p_phong, mat.tess_params.w);
    }

    // Compute only `clip.w` via a single dot product (saves a full 4x4 `mul(mvp)` on every displaced vertex!).
    float base_w = preciseDot4(mvp[3], float4(p_local, 1.0));
    float view_z = max(base_w, max(cam.cull_limits.w, 0.05));
    float fade = (low_tess_dist > 0.0)
        ? (1.0 - saturate((view_z - low_tess_dist) / max(low_tess_dist, 1e-3)))
        : 1.0;

    float dh = 0.0;

    // 2. Systematic RVT Height/Displacement (`HeightDisp.g`, meters)
    if ((flags & (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_RVT_WRITER))
        == (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_RVT_WRITER))
    {
        float3 abs_wp = preciseMul4(model, float4(p_local, 1.0)).xyz + cam.camera_world_pos.xyz;
        float rvt_dh = rvtSampleDisplacementDelta(cam, abs_wp.xz);
        dh += (rvt_dh * rcp(max(inst_scale, 1e-4))) * fade;
    }

    // 3. Heightmap Texture OR Seamless 3D Procedural Micro-Relief
    if ((flags & MAT_FLAG_TESSELLATE_HEIGHT_MAP) != 0u && mat.tess_params.x > 0.0 && fade > 1e-4) {
        float uv_scale = asfloat(mat.tess_extra.y);
        uint disp_slot = mat.tess_extra.x;
        float h = 0.5;
        if (disp_slot != 0xFFFFFFFFu && vt_table_bda != 0) {
            // UE6 uniform mip selection from camera depth & UV density -> zero cracks across edges!
            float focal = cameraFocalPixels(cam);
            float tri_world_len = max(view_z / max(focal * inv_dice_rate, 1.0), 1e-4);
            GpuVtDescriptor d = ((GpuVtDescriptor*)vt_table_bda)[disp_slot];
            float tex_dim = float(max(d.width, 64u));
            float uniform_lod = max(log2(max(tri_world_len * uv_scale * tex_dim * 0.25, 1.0)), 0.0);
            h = sampleDisplacementTextureUniform(cam, vt_table_bda, disp_slot, uv * uv_scale, uniform_lod);
        } else {
            // Seamless 3D local-space rocky ridge relief (crack-free across any UV layout!)
            h = proceduralMicroRelief3D(p_local, max(uv_scale, 0.5));
        }
        dh += (h - mat.tess_params.y) * mat.tess_params.x * fade;
    }

    p_local += n_linear * dh;
    return preciseMul4(mvp, float4(p_local, 1.0));
}

/// Finite-difference surface normal perturbation for `MAT_FLAG_TESSELLATE_HEIGHT_MAP` in `MaterialResolve`.
float3 perturbDisplacedHeightNormal(
    GpuCamera cam,
    GpuVisFrameDesc vf,
    GpuMaterial mat,
    float3 local_pos,
    float3 world_nrm,
    float3x3 inst_model_3x3,
    float3 ddx_wp,
    float3 ddy_wp,
    float2 uv,
    float2 ddx_uv,
    float2 ddy_uv,
    uint2 px,
    float inst_scale
) {
    uint flags = mat.extra_slots.w;
    if ((flags & MAT_FLAG_TESSELLATE_HEIGHT_MAP) == 0u || mat.tess_params.x <= 1e-5) {
        return world_nrm;
    }
    float uv_scale = asfloat(mat.tess_extra.y);
    uint disp_slot = mat.tess_extra.x;
    float mag = mat.tess_params.x * inst_scale;

    if (disp_slot != 0xFFFFFFFFu && vf.vt_table_bda != 0) {
        GpuVtDescriptor d = ((GpuVtDescriptor*)vf.vt_table_bda)[disp_slot];
        float2 suv = uv * uv_scale;
        float lod = max(vtLod(d, ddx_uv * uv_scale, ddy_uv * uv_scale), 0.0);
        // Emit SVT residency feedback so tiled displacement heightmaps stream to crisp Mip 0!
        if ((d.flags & VT_FLAG_TILED_SVT) != 0u && vf.svt_feedback_bda != 0) {
            uint desc_vt_id = (d.flags >> 16u) & 0xFFFu;
            uint max_mip = max(d.mip_levels, 1u) - 1u;
            uint req_mip = min(uint(floor(lod)), max_mip);
            uint gx = vtTilesDim(d.width, req_mip);
            uint gy = vtTilesDim(d.height, req_mip);
            uint mip_w = max(d.width >> req_mip, 1u);
            uint mip_h = max(d.height >> req_mip, 1u);
            float2 uv_w = saturate(suv - floor(suv));
            uint tx = min(uint(floor(uv_w.x * float(mip_w) * (1.0 / SVT_TILE_INNER_F))), gx - 1u);
            uint ty = min(uint(floor(uv_w.y * float(mip_h) * (1.0 / SVT_TILE_INNER_F))), gy - 1u);
            emitSvtFeedbackKey(
                desc_vt_id, req_mip, tx, ty,
                vf.svt_feedback_bda, cam.feedback_mask,
                px, cam.screen_and_counts.w, 15u
            );
        }
        float mip_scale = exp2(min(lod, 4.0));
        float step_uv = (1.5 * mip_scale) / float(max(d.width, 64u));
        float hL = sampleDisplacementTextureUniform(cam, vf.vt_table_bda, disp_slot, suv - float2(step_uv, 0.0), lod);
        float hR = sampleDisplacementTextureUniform(cam, vf.vt_table_bda, disp_slot, suv + float2(step_uv, 0.0), lod);
        float hD = sampleDisplacementTextureUniform(cam, vf.vt_table_bda, disp_slot, suv - float2(0.0, step_uv), lod);
        float hU = sampleDisplacementTextureUniform(cam, vf.vt_table_bda, disp_slot, suv + float2(0.0, step_uv), lod);

        // Exact signed surface gradient: `grad_S(u) = T / det_area`, `grad_S(v) = B / det_area`
        // (distance-invariant units `[UV / m]` with exact sign under Vulkan Y-down `det_area < 0`).
        float det_area = dot(world_nrm, cross(ddx_wp, ddy_wp));
        if (abs(det_area) > 1e-10) {
            float3 dp2perp = cross(ddy_wp, world_nrm);
            float3 dp1perp = cross(world_nrm, ddx_wp);
            float3 grad_u = (dp2perp * ddx_uv.x + dp1perp * ddy_uv.x) / det_area;
            float3 grad_v = (dp2perp * ddx_uv.y + dp1perp * ddy_uv.y) / det_area;
            float scale_h = (mag * uv_scale) / max(2.0 * step_uv, 1e-6);
            float3 grad_h = ((hR - hL) * grad_u + (hU - hD) * grad_v) * scale_h;
            float g2 = dot(grad_h, grad_h);
            if (g2 > 16.0) grad_h *= 4.0 * rsqrt(g2);
            return normalize(world_nrm - grad_h);
        }
        return world_nrm;
    } else {
        // 3D central-difference gradient of `proceduralMicroRelief3D` transformed from object-local
        // space into world space via `invert3x3(inst_model_3x3)^T` (canceling uniform `inst_scale`).
        float freq = max(uv_scale, 0.5);
        float eps = 0.025 / freq;
        float gx = proceduralMicroRelief3D(local_pos + float3(eps, 0, 0), freq)
                 - proceduralMicroRelief3D(local_pos - float3(eps, 0, 0), freq);
        float gy = proceduralMicroRelief3D(local_pos + float3(0, eps, 0), freq)
                 - proceduralMicroRelief3D(local_pos - float3(0, eps, 0), freq);
        float gz = proceduralMicroRelief3D(local_pos + float3(0, 0, eps), freq)
                 - proceduralMicroRelief3D(local_pos - float3(0, 0, eps), freq);
        float3 grad_local = float3(gx, gy, gz) * (mag / (2.0 * eps));
        float3 grad_world = mul(grad_local, invert3x3(inst_model_3x3));
        float3 surf_grad = grad_world - world_nrm * dot(grad_world, world_nrm);
        return normalize(world_nrm - surf_grad * 0.65);
    }
}

// =============================================================================
// 8. UE6 `Barycentrics.ush` 2-Iteration Displaced Barycentric Inverse Solver!
// Zero extra bits needed in `VisBuffer64`: recovers exact `(u,v,w)` & `(ddx,ddy)`
// directly from `(px, VisBufferDepth)` + undisplaced base triangle `(P0..2, N0..2)`.
// =============================================================================
struct DisplacedBary {
    float3 lambda;
    float3 ddx;
    float3 ddy;
};

float3 rayTriIntersectBary(float3 o, float3 rd, float3 v0, float3 v1, float3 v2) {
    float3 e01 = v1 - v0;
    float3 e02 = v2 - v0;
    float3 o0 = o - v0;
    float3 dir_x_e02 = cross(rd, e02);
    float det = dot(e01, dir_x_e02);
    if (abs(det) < 1e-12) {
        return float3(1.0 / 3.0);
    }
    float inv_det = 1.0 / det;
    float3 uvw;
    uvw.y = inv_det * dot(o0, dir_x_e02);
    uvw.z = inv_det * dot(rd, cross(o0, e01));
    uvw.x = 1.0 - uvw.y - uvw.z;
    return uvw;
}

float3 closestPointBary(float3 p, float3 v0, float3 v1, float3 v2) {
    float3 tri_normal = cross(v2 - v0, v1 - v0);
    return rayTriIntersectBary(p, tri_normal, v0, v1, v2);
}

DisplacedBary computeDisplacedBary(
    float3 camera_local,
    float3 pos_pixel,
    float3 pos_pixel_x,
    float3 pos_pixel_y,
    float3 p0, float3 p1, float3 p2,
    float3 n0, float3 n1, float3 n2
) {
    // Exact UE6 2-iteration normal-projection solver (`Barycentrics.ush:143-185`)
    [unroll]
    for (uint j = 0u; j < 2u; ++j) {
        float3 uvw = closestPointBary(pos_pixel, p0, p1, p2);
        uvw = max(float3(0.0), uvw);
        float sum_uvw = uvw.x + uvw.y + uvw.z;
        uvw = (sum_uvw > 1e-7) ? (uvw / sum_uvw) : float3(1.0 / 3.0);

        float3 closest_pt = p0 * uvw.x + p1 * uvw.y + p2 * uvw.z;
        float3 closest_nrm = n0 * uvw.x + n1 * uvw.y + n2 * uvw.z;
        float n2_len = max(dot(closest_nrm, closest_nrm), 1e-8);
        float disp = dot(pos_pixel - closest_pt, closest_nrm) / n2_len;

        p0 += n0 * disp;
        p1 += n1 * disp;
        p2 += n2 * disp;
    }

    DisplacedBary out_b;
    out_b.lambda = closestPointBary(pos_pixel, p0, p1, p2);
    // Project neighbor pixel rays onto the converged displaced triangle plane for exact derivatives!
    out_b.ddx = rayTriIntersectBary(camera_local, pos_pixel_x - camera_local, p0, p1, p2) - out_b.lambda;
    out_b.ddy = rayTriIntersectBary(camera_local, pos_pixel_y - camera_local, p0, p1, p2) - out_b.lambda;
    return out_b;
}

uint4 encodeChildPatch(GpuCamera cam, uint header, SplitPatch sp, TessellatedPatch tp, uint local_item) {
    uint3 sub_vi = tp.getIndexes(cam, local_item);
    return uint4(
        header,
        encodeBarycentrics(sp.transformBary(tp.getVert(cam, sub_vi.x))),
        encodeBarycentrics(sp.transformBary(tp.getVert(cam, sub_vi.y))),
        encodeBarycentrics(sp.transformBary(tp.getVert(cam, sub_vi.z)))
    );
}
