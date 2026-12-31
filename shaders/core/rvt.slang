// =============================================================================
// Systematic UE6-Modeled Runtime Virtual Texture (RVT) Sampling & Unified Feedback
// =============================================================================

// Page-table entry bit 21: set iff the resident physical tile was baked with a height/AO stamp.
static const uint RVT_PAGE_FLAG_HAS_HEIGHT_DETAIL = 1u << 21u;

struct RvtTrampleContext {
    GpuRvtVolume vol;
    float3x3     inv_model;
    bool         active;
};

struct RvtSurfaceSample {
    float3 albedo;
    float3 normal;
    float  roughness;
    float  metallic;
    float  coatCoverage;
    float  paletteMask;
    bool   valid;
};

struct RvtHeightSample {
    float world_height;
    float disp_delta;
    bool  valid;
};

// Color.a is UNORM8. Zero clears the tile, [128, 255] carries a valid writer's
// static palette coating mask. Filtering into an empty texel can only reduce it.
float rvtSurfaceAlpha(float valid, float coatMask) {
    return valid * (128.0 + 127.0 * saturate(coatMask)) * (1.0 / 255.0);
}

// The matrix acts on linear dry reflectance. Never grade the snow on top.
float3 gradeGroundPalette(float3 dry, float weight, GpuWorldSurfaceParams ws) {
    if (weight <= 0.0) return dry;
    float3 graded = float3(dot(ws.palette_r, dry), dot(ws.palette_g, dry), dot(ws.palette_b, dry));
    return saturate(lerp(dry, graded, weight));
}

float4 coatPaletteSurface(float4 dry, float coverage, GpuWorldSurfaceParams ws) {
    return lerp(dry, ws.coat_tint_rough, 0.94 * coverage);
}

bool rvtLookupVolume(
    GpuCamera cam,
    bool surface,
    float2 world_xz,
    out GpuRvtVolume out_vol,
    out float2 out_uv
) {
    out_vol = (GpuRvtVolume)0;
    out_uv = float2(0.0);
    if (cam.rvt_table_bda == 0) return false;
    GpuRvtVolumeTable* tbl = (GpuRvtVolumeTable*)cam.rvt_table_bda;
    uint vol_idx = surface ? tbl->active_surface_vol : tbl->active_height_vol;
    if (vol_idx >= tbl->volume_count || vol_idx >= RVT_MAX_VOLUMES) return false;
    GpuRvtVolume vol = tbl->volumes[vol_idx];
    uint req_flag = surface ? RVT_VOL_FLAG_HAS_SURFACE : RVT_VOL_FLAG_HAS_HEIGHT;
    if ((vol.atlas_slots_flags.w & req_flag) == 0u) return false;

    float2 uv = (world_xz - vol.world_bounds.xy) * vol.world_bounds.z;
    if (any(uv <= 0.002) || any(uv >= 0.998)) return false;
    out_vol = vol;
    out_uv = uv;
    return true;
}

void rvtTileClampBounds(float2 phys_uv, float inv_atlas, out float2 out_min, out float2 out_max) {
    float tile_stride_uv = SVT_TILE_STRIDE_F * inv_atlas;
    out_min = floor(phys_uv / tile_stride_uv) * tile_stride_uv + 0.5 * inv_atlas;
    out_max = out_min + (SVT_TILE_STRIDE_F - 1.0) * inv_atlas;
}

bool rvtResolvePhysicalUvEntry(
    GpuRvtVolume vol,
    float2 uv,
    uint req_mip,
    out float2 out_phys_uv,
    out float  out_res_mip_dim,
    out float  out_inv_atlas,
    out uint2  out_tile,
    out uint   out_entry
) {
    out_phys_uv = float2(0.0);
    out_res_mip_dim = 128.0;
    out_inv_atlas = 1.0;
    out_tile = uint2(0u);
    out_entry = 0u;
    if (vol.page_table_bda == 0 || (vol.atlas_slots_flags.w & RVT_VOL_FLAG_ACTIVE) == 0u) return false;

    uint res = max(vol.dims_and_id.x, 128u);
    uint max_mip = max(vol.dims_and_id.y, 1u) - 1u;
    req_mip = min(req_mip, max_mip);
    uint gx = vtTilesDim(res, req_mip);
    uint mip_dim = max(res >> req_mip, 1u);
    uint tx = min(uint(floor(uv.x * float(mip_dim) * (1.0 / SVT_TILE_INNER_F))), gx - 1u);
    uint ty = min(uint(floor(uv.y * float(mip_dim) * (1.0 / SVT_TILE_INNER_F))), gx - 1u);
    out_tile = uint2(tx, ty);

    uint pt_idx = vtMipTableOffset(res, res, req_mip) + ty * gx + tx;
    uint entry = ((uint*)vol.page_table_bda)[pt_idx];
    if ((entry & (1u << 20u)) == 0u) return false;
    out_entry = entry;

    uint phys_tx = entry & 0xFFu;
    uint phys_ty = (entry >> 8u) & 0xFFu;
    uint res_mip = (entry >> 16u) & 0xFu;
    uint res_gx = vtTilesDim(res, res_mip);
    float res_dim = float(max(res >> res_mip, 1u));
    uint mip_shift = (res_mip >= req_mip) ? (res_mip - req_mip) : 0u;
    uint res_tx = min(tx >> mip_shift, res_gx - 1u);
    uint res_ty = min(ty >> mip_shift, res_gx - 1u);

    float2 res_texel = uv * res_dim;
    float2 in_tile = clamp(
        res_texel - float2(float(res_tx), float(res_ty)) * SVT_TILE_INNER_F,
        float2(-SVT_TILE_BORDER_F + 0.5),
        float2(SVT_TILE_INNER_F + SVT_TILE_BORDER_F - 0.5)
    );
    float atlas_dim = float(max(vol.dims_and_id.z, 1u)) * SVT_TILE_STRIDE_F;
    float inv_atlas = 1.0 / atlas_dim;
    out_phys_uv = (float2(float(phys_tx), float(phys_ty)) * SVT_TILE_STRIDE_F
                 + SVT_TILE_BORDER_F + in_tile) * inv_atlas;
    out_res_mip_dim = res_dim;
    out_inv_atlas = inv_atlas;
    return true;
}

bool rvtResolvePhysicalUv(
    GpuRvtVolume vol,
    float2 uv,
    uint req_mip,
    out float2 out_phys_uv,
    out float  out_res_mip_dim,
    out float  out_inv_atlas,
    out uint2  out_tile
) {
    uint unused_entry;
    return rvtResolvePhysicalUvEntry(
        vol, uv, req_mip, out_phys_uv, out_res_mip_dim, out_inv_atlas, out_tile, unused_entry
    );
}

RvtSurfaceSample rvtSampleSurface<let EMIT_FEEDBACK:bool, let COLOR_ONLY:bool = false>(
    GpuCamera cam,
    GpuVisFrameDesc vf,
    GpuWorldSurfaceParams ws,
    float2 world_xz,
    float2 ddx_xz,
    float2 ddy_xz,
    uint2 px
) {
    RvtSurfaceSample o = (RvtSurfaceSample)0;
    GpuRvtVolume vol;
    float2 uv;
    if (!rvtLookupVolume(cam, true, world_xz, vol, uv)) return o;

    float res_f = float(max(vol.dims_and_id.x, 128u));
    float2 ddx_uv = ddx_xz * vol.world_bounds.z;
    float2 ddy_uv = ddy_xz * vol.world_bounds.z;
    float2 sx = ddx_uv * res_f;
    float2 sy = ddy_uv * res_f;
    float a2 = dot(sx, sx);
    float b2 = dot(sy, sy);
    float lod = max(0.5 * log2(max(1.0, max(min(a2, b2), max(a2, b2) * 0.015625))) - 0.5, 0.0);
    uint max_mip = max(vol.dims_and_id.y, 1u) - 1u;
    uint req_mip = min(uint(floor(lod)), max_mip);

    float2 phys_uv;
    float res_dim;
    float inv_atlas;
    uint2 tile;
    if (!rvtResolvePhysicalUv(vol, uv, req_mip, phys_uv, res_dim, inv_atlas, tile)) return o;

    if (EMIT_FEEDBACK && vf.svt_feedback_bda != 0) {
        emitSvtFeedbackKey(
            vol.dims_and_id.w, req_mip, tile.x, tile.y,
            vf.svt_feedback_bda, cam.feedback_mask,
            px, cam.screen_and_counts.w, 11u
        );
    }

    float2 phys_ddx = ddx_uv * res_dim * inv_atlas;
    float2 phys_ddy = ddy_uv * res_dim * inv_atlas;
    float max_grad = 3.5 * inv_atlas;
    float max_grad2 = max_grad * max_grad;
    float lx2 = dot(phys_ddx, phys_ddx);
    if (lx2 > max_grad2) phys_ddx *= (max_grad * rsqrt(lx2));
    float ly2 = dot(phys_ddy, phys_ddy);
    if (ly2 > max_grad2) phys_ddy *= (max_grad * rsqrt(ly2));

    float4 col_srgb = gTextures[vol.atlas_slots_flags.x].SampleGrad(
        gSamplers[SAMPLER_ANISO_CLAMP], phys_uv, phys_ddx, phys_ddy
    );
    if (col_srgb.a < 0.25) return o;
    o.paletteMask = saturate((col_srgb.a * 255.0 - 128.0) * (1.0 / 127.0));
    o.coatCoverage = o.paletteMask * saturate(ws.coat_altitude.z);
    float3 dry = gradeGroundPalette(srgbToLinear(col_srgb.rgb), o.paletteMask * saturate(ws.palette_weight), ws);
    if (COLOR_ONLY) {
        o.albedo = lerp(dry, ws.coat_tint_rough.rgb, 0.94 * o.coatCoverage);
        o.valid = true;
        return o;
    }
    float4 nrm_rm = gTextures[vol.atlas_slots_flags.y].SampleGrad(
        gSamplers[SAMPLER_ANISO_CLAMP], phys_uv, phys_ddx, phys_ddy
    );
    float4 surface = coatPaletteSurface(float4(dry, nrm_rm.z), o.coatCoverage, ws);
    o.albedo = surface.rgb;
    o.normal = octDecode(nrm_rm.xy * 2.0 - 1.0);
    o.roughness = clamp(surface.w, 0.06, 0.99);
    o.metallic = saturate(nrm_rm.w);
    o.valid = true;
    return o;
}

bool rvtResolveHeightTile<let EMIT_FEEDBACK:bool>(
    GpuCamera cam,
    GpuVisFrameDesc vf,
    float2 world_xz,
    float2 ddx_xz,
    float2 ddy_xz,
    uint2 px,
    out GpuRvtVolume out_vol,
    out float2 out_phys_uv,
    out float out_res_dim,
    out float out_inv_atlas
) {
    out_vol = (GpuRvtVolume)0;
    out_phys_uv = float2(0.0);
    out_res_dim = 128.0;
    out_inv_atlas = 1.0;
    float2 uv;
    if (!rvtLookupVolume(cam, false, world_xz, out_vol, uv)) return false;

    float res_f = float(max(out_vol.dims_and_id.x, 128u));
    float2 sx = ddx_xz * out_vol.world_bounds.z * res_f;
    float2 sy = ddy_xz * out_vol.world_bounds.z * res_f;
    float lod = max(0.5 * log2(max(1.0, max(dot(sx, sx), dot(sy, sy)))) - 0.5, 0.0);
    uint max_mip = max(out_vol.dims_and_id.y, 1u) - 1u;
    uint req_mip = min(uint(floor(lod)), max_mip);

    uint2 tile;
    if (!rvtResolvePhysicalUv(out_vol, uv, req_mip, out_phys_uv, out_res_dim, out_inv_atlas, tile)) {
        return false;
    }

    if (EMIT_FEEDBACK && vf.svt_feedback_bda != 0) {
        emitSvtFeedbackKey(
            out_vol.dims_and_id.w, req_mip, tile.x, tile.y,
            vf.svt_feedback_bda, cam.feedback_mask,
            px, cam.screen_and_counts.w, 13u
        );
    }
    return true;
}

RvtHeightSample rvtSampleHeight<let EMIT_FEEDBACK:bool>(
    GpuCamera cam,
    GpuVisFrameDesc vf,
    float2 world_xz,
    float2 ddx_xz,
    float2 ddy_xz,
    uint2 px,
    out float out_blend_height_m
) {
    RvtHeightSample o = (RvtHeightSample)0;
    out_blend_height_m = 0.0;
    GpuRvtVolume vol;
    float2 phys_uv;
    float res_dim;
    float inv_atlas;
    if (!rvtResolveHeightTile<EMIT_FEEDBACK>(cam, vf, world_xz, ddx_xz, ddy_xz, px, vol, phys_uv, res_dim, inv_atlas)) {
        return o;
    }

    float4 h = gTextures[vol.atlas_slots_flags.z].SampleLevel(
        gSamplers[SAMPLER_LINEAR_CLAMP], phys_uv, 0
    );
    if (h.w < 0.25) return o;
    o.world_height = h.x;
    o.disp_delta = h.y;
    o.valid = true;
    out_blend_height_m = vol.height_and_blend.z;
    return o;
}

// Vertex-stage RVT dynamic displacement delta (`HeightDisp.g`, meters) with smooth volume-edge fade.
float rvtSampleDisplacementDelta(GpuCamera cam, float2 world_xz) {
    GpuRvtVolume vol;
    float2 uv;
    if (!rvtLookupVolume(cam, false, world_xz, vol, uv)) return 0.0;

    float2 phys_uv;
    float res_dim;
    float inv_atlas;
    uint2 tile;
    if (!rvtResolvePhysicalUv(vol, uv, 0u, phys_uv, res_dim, inv_atlas, tile)) return 0.0;

    float edge = smoothstep(0.002, 0.02, uv.x) * smoothstep(0.998, 0.98, uv.x)
               * smoothstep(0.002, 0.02, uv.y) * smoothstep(0.998, 0.98, uv.y);
    float4 h = gTextures[vol.atlas_slots_flags.z].SampleLevel(
        gSamplers[SAMPLER_LINEAR_CLAMP], phys_uv, 0
    );
    return (h.w > 0.25) ? (h.y * edge) : 0.0;
}

// Pre-resolved RVT volume foliage trampling sample (skips 96 B volume lookup & returns 0 on unstamped tiles).
float rvtSampleFoliageTrampleVol(GpuRvtVolume vol, float2 world_xz, out float2 out_push_xz) {
    out_push_xz = float2(0.0, 0.0);
    float2 uv = (world_xz - vol.world_bounds.xy) * vol.world_bounds.z;
    if (any(uv <= 0.002) || any(uv >= 0.998)) return 0.0;

    float2 phys_uv;
    float res_dim;
    float inv_atlas;
    uint2 tile;
    uint entry;
    if (!rvtResolvePhysicalUvEntry(vol, uv, 0u, phys_uv, res_dim, inv_atlas, tile, entry)) return 0.0;
    if ((entry & RVT_PAGE_FLAG_HAS_HEIGHT_DETAIL) == 0u) return 0.0;

    uint slot = vol.atlas_slots_flags.z;
    float4 c = gTextures[slot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], phys_uv, 0);
    if (c.w <= 0.25) return 0.0;
    float trample = saturate((1.0 - c.z) * 1.45);
    if (trample <= 0.01) return 0.0;

    float step_uv = 2.0 * inv_atlas;
    float2 tile_min, tile_max;
    rvtTileClampBounds(phys_uv, inv_atlas, tile_min, tile_max);
    float aL = gTextures[slot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], clamp(phys_uv - float2(step_uv, 0.0), tile_min, tile_max), 0).z;
    float aR = gTextures[slot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], clamp(phys_uv + float2(step_uv, 0.0), tile_min, tile_max), 0).z;
    float aD = gTextures[slot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], clamp(phys_uv - float2(0.0, step_uv), tile_min, tile_max), 0).z;
    float aU = gTextures[slot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], clamp(phys_uv + float2(0.0, step_uv), tile_min, tile_max), 0).z;
    float2 g = float2(aR - aL, aU - aD);
    float glen = length(g);
    out_push_xz = (glen > 1e-4) ? (g / glen) : float2(1.0, 0.0);
    return trample;
}

// Vertex-stage RVT foliage trampling field (`1 - HeightDisp.z` cavity AO + 4-tap outward bend direction).
float rvtSampleFoliageTrample(GpuCamera cam, float2 world_xz, out float2 out_push_xz) {
    out_push_xz = float2(0.0, 0.0);
    GpuRvtVolume vol;
    float2 uv;
    if (!rvtLookupVolume(cam, false, world_xz, vol, uv)) return 0.0;
    return rvtSampleFoliageTrampleVol(vol, world_xz, out_push_xz);
}

bool hasClusterRvtFoliageTrample(GpuCamera cam, uint mat_idx) {
    if (cam.rvt_table_bda == 0 || cam.cull_materials_bda == 0) return false;
    uint mflags = ((GpuMaterial*)cam.cull_materials_bda)[mat_idx].extra_slots.w;
    return (mflags & (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_VERTEX_PALETTE | MAT_FLAG_RVT_WRITER))
        == (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_VERTEX_PALETTE);
}

RvtTrampleContext initRvtTrampleContext(GpuCamera cam, float4x4 model_rel, bool want_trample) {
    RvtTrampleContext ctx = (RvtTrampleContext)0;
    ctx.active = false;
    if (!want_trample || cam.rvt_table_bda == 0) return ctx;
    GpuRvtVolumeTable* tbl = (GpuRvtVolumeTable*)cam.rvt_table_bda;
    uint vol_idx = tbl->active_height_vol;
    if (vol_idx >= tbl->volume_count || vol_idx >= RVT_MAX_VOLUMES) return ctx;
    GpuRvtVolume vol = tbl->volumes[vol_idx];
    if ((vol.atlas_slots_flags.w & (RVT_VOL_FLAG_HAS_HEIGHT | RVT_VOL_FLAG_ACTIVE))
            != (RVT_VOL_FLAG_HAS_HEIGHT | RVT_VOL_FLAG_ACTIVE)
        || vol.page_table_bda == 0)
    {
        return ctx;
    }
    ctx.vol = vol;
    ctx.inv_model = invert3x3((float3x3)model_rel);
    ctx.active = true;
    return ctx;
}

void applyClusterRvtFoliageTrampleCtx(
    RvtTrampleContext ctx,
    float3 cam_world_pos,
    float4x4 model_rel,
    float uv_y,
    inout float3 local_pos
) {
    if (!ctx.active || uv_y <= 0.05) return;
    float3 abs_wp = mul(model_rel, float4(local_pos, 1.0)).xyz + cam_world_pos;
    float2 push_xz;
    float trample = rvtSampleFoliageTrampleVol(ctx.vol, abs_wp.xz, push_xz);
    if (trample > 0.01) {
        float bend = trample * uv_y;
        local_pos.y *= (1.0 - 0.72 * bend);
        float3 push_local = mul(ctx.inv_model, float3(push_xz.x, 0.0, push_xz.y));
        local_pos += push_local * (0.28 * bend);
    }
}

void applyClusterRvtFoliageTrampleUnchecked(GpuCamera cam, float4x4 model_rel, float uv_y, inout float3 local_pos) {
    if (uv_y <= 0.05) return;
    float3 abs_wp = mul(model_rel, float4(local_pos, 1.0)).xyz + cam.camera_world_pos.xyz;
    float2 push_xz;
    float trample = rvtSampleFoliageTrample(cam, abs_wp.xz, push_xz);
    if (trample > 0.01) {
        float bend = trample * uv_y;
        local_pos.y *= (1.0 - 0.72 * bend);
        float3 push_local = mul(invert3x3((float3x3)model_rel), float3(push_xz.x, 0.0, push_xz.y));
        local_pos += push_local * (0.28 * bend);
    }
}

// Per-pixel 4-tap finite-difference normal perturbation from paged RVT HeightDisp layer, returning cavity AO.
float rvtApplyHeightDetail(
    GpuCamera cam,
    GpuVisFrameDesc vf,
    float2 world_xz,
    float2 ddx_xz,
    float2 ddy_xz,
    uint2 px,
    inout float3 wn
) {
    GpuRvtVolume vol;
    float2 phys_uv;
    float res_dim;
    float inv_atlas;
    if (!rvtResolveHeightTile<true>(cam, vf, world_xz, ddx_xz, ddy_xz, px, vol, phys_uv, res_dim, inv_atlas)) {
        return 1.0;
    }

    uint slot = vol.atlas_slots_flags.z;
    float4 c = gTextures[slot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], phys_uv, 0);
    if (c.w < 0.25) return 1.0;

    float step_uv = 1.5 * inv_atlas;
    float2 tile_min, tile_max;
    rvtTileClampBounds(phys_uv, inv_atlas, tile_min, tile_max);
    float4 tL = gTextures[slot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], clamp(phys_uv - float2(step_uv, 0.0), tile_min, tile_max), 0);
    float4 tR = gTextures[slot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], clamp(phys_uv + float2(step_uv, 0.0), tile_min, tile_max), 0);
    float4 tD = gTextures[slot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], clamp(phys_uv - float2(0.0, step_uv), tile_min, tile_max), 0);
    float4 tU = gTextures[slot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], clamp(phys_uv + float2(0.0, step_uv), tile_min, tile_max), 0);
    float hL = (tL.w >= 0.25) ? tL.y : c.y;
    float hR = (tR.w >= 0.25) ? tR.y : c.y;
    float hD = (tD.w >= 0.25) ? tD.y : c.y;
    float hU = (tU.w >= 0.25) ? tU.y : c.y;

    float world_step = max((vol.world_bounds.w / max(res_dim, 1.0)) * 3.0, 0.03);
    float dhdx = (hR - hL) / world_step;
    float dhdz = (hU - hD) / world_step;
    if (abs(dhdx) + abs(dhdz) > 1e-4) {
        wn = normalize(wn + float3(-dhdx * 1.45, 0.0, -dhdz * 1.45));
    }
    return saturate(c.z);
}
