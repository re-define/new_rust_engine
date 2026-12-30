// One authored surface for raster gradients and secondary ray cones. The
// compiler specializes shading for raster bins; traced hits select at run time.
#include "core/surface.slang"
#include "core/noise.slang"

// Only simple ground palettes can defer weather to sampling. A custom
// material program or base scale must still see the authored color order.
bool liveGroundPalette(GpuMaterial mat) {
    uint flags = MAT_FLAG_VERTEX_PALETTE | MAT_FLAG_TOP_COAT;
    return mat.program == 0 && mat.emissive_and_coat.w <= 1.0
        && (mat.extra_slots.w & (flags | MAT_FLAG_BASE_SCALE)) == flags;
}

float paletteCoatMask(float3 world, float normalY, GpuWorldSurfaceParams ws) {
    float noise = vnoise2(world.xz * 0.14 + float2(world.y * 0.12, 0.0));
    return smoothstep(0.46, 0.74, normalY + (noise - 0.5) * 0.24)
        * smoothstep(ws.ground_tint_prop_alt.w, ws.weather_and_globals.y, world.y);
}

float3 perturbNormalAnalytic(float3 N, float3 dp1, float3 dp2, float2 duv1, float2 duv2, float3 mapN) {
    // Schuler cotangent frame: `dp2perp*duv1 + dp1perp*duv2 = det_area * grad_S(uv)` where
    // `det_area = dot(N, cross(dp1, dp2))` is negative under Vulkan Y-down primary raster and
    // positive under right-handed ray footprints. Multiplying by `sign(det_area)` makes `T = +grad(u)`
    // and `B = +grad(v)` identically across primary raster and secondary rays; OpenGL/glTF normal maps
    // encode `+Y` toward top (`-v` in top-left UV), so `mapN.y` applies along `-B`.
    float3 dp2perp = cross(dp2, N);
    float3 dp1perp = cross(N, dp1);
    float3 T = dp2perp * duv1.x + dp1perp * duv2.x;
    float3 B = dp2perp * duv1.y + dp1perp * duv2.y;
    float max_len = max(dot(T, T), dot(B, B));
    if (max_len < 1e-10) return N;
    // Scalar triple product `dot(cross(N, dp1), dp2) == dot(N, cross(dp1, dp2))` reuses `dp1perp`!
    float s = (dot(dp1perp, dp2) < 0.0) ? -1.0 : 1.0;
    float invmax = rsqrt(max_len);
    return normalize(T * (s * mapN.x * invmax) - B * (s * mapN.y * invmax) + N * mapN.z);
}


float3 uvTangent(float3 n, float3 dx, float3 dy, float2 du, float2 dv) {
    float3 tangent = (dx*dv.y-dy*du.y) * (du.x*dv.y-du.y*dv.x<0 ? -1.0 : 1.0);
    float3 axis = abs(n.y)<0.99 ? float3(0,1,0) : float3(1,0,0);
    return unitOr(tangent-n*dot(n,tangent),normalize(cross(axis,n)));
}

void evaluateTriplanarTerrain<let PROBE_FAST : bool>(
    GpuCamera cam,
    GpuVisFrameDesc vf,
    GpuMaterial mat,
    GpuWorldSurfaceParams ws,
    float3 abs_wp,
    float3 ddx_wp,
    float3 ddy_wp,
    uint2 px,
    float svt_mip_bias,
    inout float3 albedo,
    inout float3 wn,
    inout float roughness,
    inout float metallic,
    out float out_variance
) {
    float macro_n = PROBE_FAST
        ? vnoise2(abs_wp.xz * 0.0042 + float2(3.1, 7.4))
        : fbm2i(abs_wp.xz * 0.0042 + float2(3.1, 7.4));
    float detail_n = PROBE_FAST
        ? vnoise2(abs_wp.xz * 0.028 + float2(abs_wp.y * 0.015, 0.0))
        : fbm2i(abs_wp.xz * 0.028 + float2(abs_wp.y * 0.015, 0.0));
    float strata_n = sin(abs_wp.y * 0.085 + macro_n * 5.2) * 0.5 + 0.5;

    float coat_cov = saturate(ws.coat_altitude.z * mat.emissive_and_coat.w);
    float coat_mask = 0.0;
    if (coat_cov > 0.001) {
        float alt_span = max(ws.coat_altitude.y - ws.coat_altitude.x, 1.0);
        float alt_coat = smoothstep(ws.coat_altitude.x, ws.coat_altitude.y, abs_wp.y + (macro_n - 0.5) * alt_span * 0.35);
        float slope_thresh = lerp(0.86, 0.64, alt_coat);
        float high_coat = smoothstep(slope_thresh - 0.08, slope_thresh + 0.09, wn.y + (detail_n - 0.5) * 0.28)
            * smoothstep(ws.coat_altitude.x * 0.6, ws.coat_altitude.x * 1.45 + 1.0, abs_wp.y);
        float low_patch = smoothstep(0.80, 0.94, wn.y)
            * smoothstep(0.28, 0.62, detail_n + 0.16 * macro_n)
            * smoothstep(ws.ground_tint_prop_alt.w, ws.ground_tint_prop_alt.w + 4.0, abs_wp.y)
            * (1.0 - smoothstep(ws.coat_altitude.x * 0.4, ws.coat_altitude.x, abs_wp.y));
        coat_mask = saturate(max(high_coat, low_patch * 0.82) * coat_cov);
    }

    float steep_mask = smoothstep(ws.strata_mask_params.z, ws.strata_mask_params.w, 1.0 - wn.y);
    float strata_mask = steep_mask
        * smoothstep(0.32, 0.68, macro_n * 0.65 + strata_n * 0.35)
        * smoothstep(ws.strata_mask_params.x, ws.strata_mask_params.y, abs_wp.y)
        * saturate(ws.strata_tint_strength.w);
    float slope_flat = smoothstep(ws.ground_mask_params.z, ws.ground_mask_params.w, wn.y);
    float ground_mask = slope_flat
        * (1.0 - smoothstep(ws.ground_mask_params.x, ws.ground_mask_params.y, abs_wp.y));
    float ground_w = ground_mask * 0.85;

    // Bitmask of terrain VT layers with non-zero blend contribution (skip 50-70% of VTs!).
    uint layerMask = PROBE_FAST ? 0u : (1u << 4u); // skip terrain normal map on diffuse probes
    if (mat.tex_slots.w != 0xFFFFFFFFu) layerMask |= 1u << 5u; // ORM modulates metallic & roughness
    if (coat_mask > 0.001) layerMask |= 1u << 1u;
    if (coat_mask < 0.999) {
        bool need_ground = ground_w > 0.001;
        bool need_strata = strata_mask > 0.001 && ground_w < 0.999;
        if (need_ground) layerMask |= 1u << 3u;
        if (need_strata) layerMask |= 1u << 2u;
        bool need_base = (strata_mask < 0.999 && ground_w < 0.999)
            || (need_strata && mat.extra_slots.y == 0xFFFFFFFFu)
            || (need_ground && mat.extra_slots.z == 0xFFFFFFFFu);
        if (need_base) layerMask |= 1u << 0u;
    }

    float strength = lerp(ws.coat_altitude.w, 0.24, coat_mask);
    TerrainMaps maps = sampleTerrainMaps<PROBE_FAST>(
        vf, cam, mat, abs_wp, ddx_wp, ddy_wp, wn,
        ws.triplanar_scales, strength, px, svt_mip_bias, layerMask
    );
    float3 rock_albedo = lerp(maps.base * 0.72, maps.strata * ws.strata_tint_strength.rgb, strata_mask);
    float3 blended = lerp(rock_albedo, maps.ground * ws.ground_tint_prop_alt.rgb, ground_w);

    // Sample terrain ORM triplanarly when authored (R=AO, G=Roughness, B=Metallic)
    if (mat.tex_slots.w != 0xFFFFFFFFu) {
        float3 orm = maps.orm;
        blended *= lerp(1.0, orm.r, 0.55);
        roughness = clamp(roughness * orm.g, 0.10, 0.98);
        metallic = saturate(metallic * orm.b);
    }

    albedo = lerp(blended, maps.coat * ws.coat_tint_rough.rgb, coat_mask) * albedo;
    roughness = lerp(lerp(roughness, 0.72, strata_mask), ws.coat_tint_rough.w, coat_mask);
    wn = maps.normal;
    out_variance = maps.variance;
}

void evaluatePaletteSurface<let PROBE_FAST : bool>(
    GpuCamera cam,
    GpuVisFrameDesc vf,
    GpuMaterial mat,
    GpuWorldSurfaceParams ws,
    uint shading_bin,
    uint mat_flags,
    float3 abs_wp,
    float3 ddx_wp,
    float3 ddy_wp,
    float2 uv,
    float3 wn,
    uint2 px,
    bool is_voxel_brick,
    float vox_ao,
    float vox_cls,
    inout float3 albedo,
    inout float roughness,
    inout float metallic
) {
    float ao_v = is_voxel_brick ? vox_ao : clamp(uv.x, 0.22, 1.0);
    float cls_v = is_voxel_brick ? vox_cls : saturate(uv.y);
    float3 secondary_c = mat.custom_vec0.rgb;
    float3 primary_c = albedo;
    float3 tip_c = lerp(primary_c * 1.20, mat.custom_vec1.rgb, saturate(mat.custom_vec0.w));
    if (shading_bin == SHADING_TOON) {
        bool sampled_rvt_grass = false;
        float grade = 0.0;
        float3 base_patch = primary_c;
#ifndef RVT_BAKE_PASS
        if (ws.palette_weight > 0.0 && (mat_flags & (MAT_FLAG_RVT_WRITER | MAT_FLAG_RVT_SAMPLE_SURFACE)) != 0u
            && liveGroundPalette(mat))
            grade = saturate(ws.palette_weight) * mat.emissive_and_coat.w;
        // Case 2 (UE6 RVT Grass-to-Terrain Fusion): test COLOR_ONLY RVT lookup FIRST so
        // Meadow grass blades skip 4-octave `fbm2i`, `RvtAtlas_NormalRough`, and `octDecode`!
        if ((mat_flags & MAT_FLAG_RVT_SAMPLE_SURFACE) != 0u && (mat_flags & MAT_FLAG_RVT_WRITER) == 0u && cam.rvt_table_bda != 0) {
            RvtSurfaceSample rvt_g = rvtSampleSurface<!PROBE_FAST, true>(cam, vf, ws, abs_wp.xz, ddx_wp.xz, ddy_wp.xz, px);
            if (rvt_g.valid) {
                base_patch = rvt_g.albedo;
                sampled_rvt_grass = true;
                if ((mat_flags & MAT_FLAG_TOP_COAT) != 0u) {
                    tip_c = gradeGroundPalette(tip_c, rvt_g.paletteMask * grade, ws);
                    tip_c = lerp(tip_c, ws.coat_tint_rough.rgb, saturate(rvt_g.coatCoverage * mat.emissive_and_coat.w));
                }
            }
        }
#endif
        if (!sampled_rvt_grass) {
            // World-space painterly color blobs (`Lerp(primary, secondary, fbm(worldXZ))`)
            float var_str = saturate(mat.custom_vec1.w);
            float patch_n = PROBE_FAST
                ? vnoise2(abs_wp.xz * 0.055 + float2(4.2, 1.9))
                : fbm2i(abs_wp.xz * 0.055 + float2(4.2, 1.9));
            float patch_w = smoothstep(0.24, 0.76, patch_n) * var_str;
            base_patch = lerp(primary_c, secondary_c, patch_w);
        }
        float3 tip_eff = sampled_rvt_grass ? lerp(base_patch * 1.24, tip_c, 0.45) : tip_c;
        float3 col = lerp(base_patch, tip_eff, smoothstep(0.45, 0.98, cls_v) * saturate(mat.custom_vec0.w));
        albedo = col * ao_v;
        float coat_cov = saturate(ws.coat_altitude.z * mat.emissive_and_coat.w);
        if (!sampled_rvt_grass && (mat_flags & MAT_FLAG_TOP_COAT) != 0u && (coat_cov > 0.001 || grade > 0.0)) {
            float mask = paletteCoatMask(abs_wp, wn.y, ws);
            albedo = gradeGroundPalette(albedo, mask * grade, ws);
            float4 coated = coatPaletteSurface(float4(albedo, roughness), mask * coat_cov, ws);
            albedo = coated.rgb;
            roughness = coated.w;
        }
        metallic = 0.0;
    } else {
        float3 col = (cls_v < 0.25) ? secondary_c : lerp(primary_c, tip_c, smoothstep(0.74, 0.98, cls_v));
        float var_str = saturate(mat.custom_vec1.w);
        float var_n = (1.0 - 0.5 * var_str) + var_str * vnoise2(abs_wp.xz * 0.045);
        albedo = col * ao_v * var_n;
        roughness = lerp(roughness, max(roughness * 0.65, 0.35), smoothstep(0.74, 0.98, cls_v));
        metallic = 0.0;
    }
}

void evaluateWaterSurface(
    GpuCamera cam,
    GpuMaterial mat,
    float3 abs_wp,
    float2 uv,
    inout float3 albedo,
    inout float3 wn,
    inout float roughness
) {
    // Unified data-driven water model: combines world-space multi-octave wave normals & UV-flow streaks
    float t = cam.camera_world_pos.w * mat.custom_vec1.x;
    float world_amp = mat.custom_vec1.y;
    float flow_spd = mat.custom_vec1.z;
    float foam_acc = 0.0;

    if (world_amp > 1e-4) {
        float2 p = abs_wp.xz;
        float2 grad = float2(0.0, 0.0);
        float crest = 0.0;
        const float2 dirs[6] = {
            float2( 0.951,  0.309),
            float2( 0.383,  0.924),
            float2(-0.487,  0.873),
            float2(-0.876, -0.482),
            float2( 0.191, -0.982),
            float2( 0.731, -0.682)
        };
        const float freqs[6]  = { 0.075, 0.135, 0.240, 0.430, 0.780, 1.380 };
        const float speeds[6] = { 0.85,  1.25, -1.65,  2.10, -2.65,  3.25 };
        const float amps[6]   = { 0.032, 0.026, 0.020, 0.015, 0.011, 0.008 };
        [unroll]
        for (int k = 0; k < 6; ++k) {
            float ph = dot(p, dirs[k]) * freqs[k] + t * speeds[k];
            float a = amps[k] * world_amp;
            grad += dirs[k] * (cos(ph) * a);
            crest += sin(ph) * a;
        }
        wn = normalize(wn + float3(grad.x, 0.0, grad.y));
        foam_acc = max(foam_acc, smoothstep(0.045 * world_amp, 0.095 * world_amp, crest));
    }

    if (flow_spd > 1e-4) {
        float streak = sin(uv.y * 42.0 - t * flow_spd + sin(uv.x * 16.0) * 1.5);
        foam_acc = max(foam_acc, smoothstep(0.55, 0.95, streak));
    }

    float foam = saturate(foam_acc * mat.custom_vec0.w);
    albedo = lerp(albedo, mat.custom_vec0.rgb, foam);
    roughness = lerp(roughness, clamp(roughness + 0.32, 0.20, 0.65), foam);
}

#ifndef RVT_BAKE_PASS
void applyRvtContactAndHeight(
    GpuCamera cam,
    GpuVisFrameDesc vf,
    GpuWorldSurfaceParams ws,
    uint mat_flags,
    float3 abs_wp,
    float3 ddx_wp,
    float3 ddy_wp,
    uint2 px,
    inout float3 albedo,
    inout float3 wn,
    inout float roughness
) {
    // Case 3 (UE6 RVT Mesh-to-Terrain Contact Blending): boulders, ruins, & roots smoothly melt into
    // the baked terrain RVT color/normal within `surface_blend_height_m` of RVT WorldHeight!
    if ((mat_flags & (MAT_FLAG_RVT_SAMPLE_SURFACE | MAT_FLAG_RVT_SAMPLE_HEIGHT))
            == (MAT_FLAG_RVT_SAMPLE_SURFACE | MAT_FLAG_RVT_SAMPLE_HEIGHT)
        && (mat_flags & MAT_FLAG_RVT_WRITER) == 0u)
    {
        float blend_h;
        RvtHeightSample rvt_h = rvtSampleHeight<true>(cam, vf, abs_wp.xz, ddx_wp.xz, ddy_wp.xz, px, blend_h);
        if (rvt_h.valid && blend_h > 0.01) {
            float above = abs_wp.y - (rvt_h.world_height + rvt_h.disp_delta);
            if (above < blend_h) {
                RvtSurfaceSample rvt_s = rvtSampleSurface<true>(cam, vf, ws, abs_wp.xz, ddx_wp.xz, ddy_wp.xz, px);
                if (rvt_s.valid) {
                    float h_mask = 1.0 - smoothstep(-0.08, blend_h, above);
                    float up_mask = smoothstep(-0.20, 0.65, wn.y);
                    float contact = saturate(h_mask * lerp(0.55, 1.0, up_mask));
                    albedo = lerp(albedo, rvt_s.albedo, contact * 0.88);
                    roughness = lerp(roughness, rvt_s.roughness, contact * 0.88);
                    wn = normalize(lerp(wn, rvt_s.normal, contact * 0.72));
                }
            }
        }
    }

    // Case 4 (UE6 RVT Paged Height/Displacement Detail): 4-tap finite-difference normals + cavity AO!
    if ((mat_flags & (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_RVT_WRITER))
        == (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_RVT_WRITER))
    {
        float disp_ao = rvtApplyHeightDetail(cam, vf, abs_wp.xz, ddx_wp.xz, ddy_wp.xz, px, wn);
        albedo *= lerp(0.72, 1.0, disp_ao);
    }
}
#endif

void evaluateSurface<let MODEL : uint>(GpuCamera cam, GpuVisFrameDesc vf, GpuMaterial mat, uint dynamicShading,
    float3 toView, float3 ddx_wp, float3 ddy_wp, float2 ddx_uv, float2 ddy_uv,
    uint2 px, bool is_voxel_brick, float vox_ao, float vox_cls,
    float3 pal_albedo, float2 pal_rm, inout SurfaceData s) {
    uint SHADING_BIN=MODEL==MATERIAL_PBR_EXTENDED ? SHADING_PBR : (MODEL<MATERIAL_BIN_COUNT ? MODEL : dynamicShading);
    GpuWorldSurfaceParams ws = *(GpuWorldSurfaceParams*)vf.world_surface_bda;
    float svt_mip_bias = ws.weather_and_globals.z;
    float3 wn = s.n;
    float2 uv = s.uv;
    float3 world_pos = s.p;
    float3 albedo = s.base;
    float roughness = s.rough;
    float metallic = s.metal;
    uint mat_flags = mat.extra_slots.w;
    float3 abs_wp = world_pos + cam.camera_world_pos.xyz;
    s.shading = SHADING_BIN;

    // Two-sided normal orientation for PBR/Toon triangle surfaces (Foliage uses symmetric two-sided BRDF!)
    if ((SHADING_BIN == SHADING_PBR || SHADING_BIN == SHADING_TOON)
        && !is_voxel_brick
        && (mat_flags & MAT_FLAG_DOUBLE_SIDED) != 0u
        && dot(wn, toView) < 0.0) {
        wn = -wn;
    }

#ifdef PROBE_FAST_MATERIAL
    static const bool PROBE_FAST = true;
#else
    static const bool PROBE_FAST = false;
#endif
    bool rvt_cached_terrain = false;
#ifndef RVT_BAKE_PASS
    // Case 1 (UE6 O(1) RVT Terrain Cache): terrain writers with `MAT_FLAG_RVT_SAMPLE_SURFACE`
    // read pre-baked multi-layer surface + decals directly from RVT in 1 lookup instead of 12+ VT samples!
    // (`SHADING_PBR` routes RVT materials to `MATERIAL_PBR_EXTENDED`, letting `cs_pbr` dead-strip all RVT code!)
    if (MODEL != SHADING_PBR
        && (mat_flags & (MAT_FLAG_RVT_WRITER | MAT_FLAG_RVT_SAMPLE_SURFACE))
            == (MAT_FLAG_RVT_WRITER | MAT_FLAG_RVT_SAMPLE_SURFACE)
        && cam.rvt_table_bda != 0)
    {
        RvtSurfaceSample rvt = rvtSampleSurface<!PROBE_FAST>(cam, vf, ws, abs_wp.xz, ddx_wp.xz, ddy_wp.xz, px);
        if (rvt.valid) {
            albedo = rvt.albedo;
            wn = rvt.normal;
            roughness = rvt.roughness;
            metallic = rvt.metallic;
            rvt_cached_terrain = true;
        }
    }
#endif

    bool triplanar = !rvt_cached_terrain && SHADING_BIN==SHADING_TERRAIN && (mat_flags&MAT_FLAG_TRIPLANAR_LAYERS)!=0;
    bool palette = !rvt_cached_terrain && (SHADING_BIN==SHADING_FOLIAGE || SHADING_BIN==SHADING_TOON) && (mat_flags&MAT_FLAG_VERTEX_PALETTE)!=0;
    bool swatch = !rvt_cached_terrain && MODEL!=SHADING_PBR && (SHADING_BIN==SHADING_PBR || SHADING_BIN==SHADING_TOON)
        && (mat_flags&MAT_FLAG_UV_LUT)!=0 && mat.tex_slots.y!=0xffffffffu && !is_voxel_brick;
    bool mapped = !rvt_cached_terrain && !triplanar && !palette && !swatch && SHADING_BIN!=SHADING_WATER;
    uint requests=MODEL!=SHADING_PBR && mat.program!=0?mat.texture_mask&7u:0;
    if(mapped) {
        requests|=MAP_ALBEDO;
        if(SHADING_BIN!=SHADING_EMITTER)
            requests|=MAP_ORM|((is_voxel_brick || PROBE_FAST)?0u:MAP_NORMAL);
    }
    SurfaceMaps tex=sampleSurfaceMaps<PROBE_FAST>(vf,cam,mat,uv,ddx_uv,ddy_uv,px,svt_mip_bias,requests);
    if (rvt_cached_terrain) {
        // Already populated from O(1) RVT Surface cache above!
    } else if (triplanar) {
        evaluateTriplanarTerrain<PROBE_FAST>(
            cam, vf, mat, ws, abs_wp, ddx_wp, ddy_wp, px, svt_mip_bias,
            albedo, wn, roughness, metallic, tex.variance
        );
    } else if (palette) {
        evaluatePaletteSurface<PROBE_FAST>(
            cam, vf, mat, ws, SHADING_BIN, mat_flags, abs_wp, ddx_wp, ddy_wp, uv, wn, px,
            is_voxel_brick, vox_ao, vox_cls, albedo, roughness, metallic
        );
    } else if (SHADING_BIN == SHADING_WATER) {
        evaluateWaterSurface(cam, mat, abs_wp, uv, albedo, wn, roughness);
    } else if (swatch) {
        albedo *= pal_albedo;
        roughness = clamp(pal_rm.x, 0.06, 0.98);
        metallic = saturate(pal_rm.y);
    } else if (SHADING_BIN == SHADING_EMITTER) {
        albedo *= tex.albedo.rgb;
    } else {
        albedo *= tex.albedo.rgb;
        if (mat.tex_slots.w != 0xffffffffu) {
            albedo *= lerp(1.0, tex.orm.r, 0.65);
            roughness = clamp(roughness * tex.orm.g, 0.08, 0.98);
            metallic = saturate(metallic * tex.orm.b);
        }
        // Foliage coat depends on the geometry normal even on voxel bricks.
        float geo_ny = wn.y;
        if (!PROBE_FAST && mat.tex_slots.z != 0xffffffffu && !is_voxel_brick)
            wn = perturbNormalAnalytic(wn, ddx_wp, ddy_wp, ddx_uv, ddy_uv, tex.normal);
        if (SHADING_BIN == SHADING_FOLIAGE) {
            float coat_cov = saturate(ws.coat_altitude.z * mat.emissive_and_coat.w);
            if ((mat_flags & MAT_FLAG_TOP_COAT) != 0u && coat_cov > 0.001) {
                float coat_alt = smoothstep(ws.coat_altitude.x * 0.7, ws.coat_altitude.y * 0.55, abs_wp.y);
                float coat_n = vnoise2(abs_wp.xz * 0.09 + float2(abs_wp.y * 0.14, 0.0));
                float coat_w = coat_alt * smoothstep(0.42, 0.85, geo_ny + (coat_n - 0.5) * 0.28) * coat_cov;
                albedo = lerp(albedo, ws.coat_tint_rough.rgb * 0.88, saturate(coat_w * 0.55));
                roughness = lerp(roughness, ws.coat_tint_rough.w, saturate(coat_w * 0.55));
            }
        } else if (SHADING_BIN == SHADING_PBR || SHADING_BIN == SHADING_TOON) {
            float coat_cov = saturate(ws.coat_altitude.z * mat.emissive_and_coat.w);
            if ((mat_flags & MAT_FLAG_TOP_COAT) != 0u && coat_cov > 0.001) {
                float coat_n = vnoise2(abs_wp.xz * 0.16 + float2(abs_wp.y * 0.18, 0.0));
                float slope_lo = (SHADING_BIN == SHADING_TOON) ? 0.48 : 0.64;
                float slope_hi = (SHADING_BIN == SHADING_TOON) ? 0.74 : 0.88;
                float top_coat = smoothstep(slope_lo, slope_hi, wn.y + (coat_n - 0.5) * 0.20)
                    * smoothstep(ws.ground_tint_prop_alt.w, ws.weather_and_globals.y, abs_wp.y)
                    * coat_cov;
                float blend_w = (SHADING_BIN == SHADING_TOON) ? 0.92 : 0.72;
                albedo = lerp(albedo, ws.coat_tint_rough.rgb * 0.96, top_coat * blend_w);
                roughness = lerp(roughness, ws.coat_tint_rough.w, top_coat * blend_w);
            }
        }
    }
#ifndef RVT_BAKE_PASS
    if (!PROBE_FAST && MODEL != SHADING_PBR && cam.rvt_table_bda != 0) {
        applyRvtContactAndHeight(cam, vf, ws, mat_flags, abs_wp, ddx_wp, ddy_wp, px, albedo, wn, roughness);
    }
#endif
    s.base = albedo;
    s.rough = roughness;

    s.n = wn;
    s.metal = metallic;
    // Skip `MAT_FLAG_BASE_SCALE` / SSA VM on `rvt_cached_terrain`: those were already baked
    // into the RVT atlas during `RVT_BAKE_PASS` and must not be squared at resolve time.
    if (!rvt_cached_terrain && (mat_flags & MAT_FLAG_BASE_SCALE) != 0) {
        s.base = saturate(s.base * mat.parameter.rgb);
        s.emission = clamp(s.emission, 0.0, 65504.0);
        s.rough = clamp(s.rough, 0.06, 0.99);
        s.metal = saturate(s.metal);
    }
#if !defined(FIXED_OPAQUE_SURFACES) && !defined(NO_INTERPRETED_MATERIALS)
    else if (!rvt_cached_terrain && MODEL != SHADING_PBR && mat.program != 0) {
        MaterialValues v = (MaterialValues)0;
        v.base = float4(albedo, s.opacity);
        v.emission = float4(s.emission, 0);
        v.properties = float4(roughness, metallic, 0, 0);
        v.uv = uv;
        v.coverage = mat.base_color.w;
        v.albedo = (mat.texture_mask & MAP_ALBEDO) != 0 ? tex.albedo : 1;
        v.orm = (mat.texture_mask & MAP_ORM) != 0 ? tex.orm : 1;
        v.detail = (mat.texture_mask & MAP_DETAIL) != 0 ? tex.detail : 1;
        if (mat.visibility_offset != 0 && mat.tex_slots.x != 0xffffffffu)
            v.coverage *= vtSampleAlpha(cam, vf.vt_table_bda, mat.tex_slots.x, uv, ddx_uv, ddy_uv);
        runMaterial(mat.program, mat.parameter, v);
        s.base = saturate(v.base.rgb);
        s.emission = clamp(v.emission.rgb, 0.0, 65504.0);
        s.rough = clamp(v.properties.x, 0.06, 0.99);
        s.metal = saturate(v.properties.y);
    }
#endif
#ifdef RVT_BAKE_PASS
    // Keep persistent RVT tiles dry/weather-independent so live wetness applies once at resolve time.
    finishSurface(s, 0.0);
#else
    finishSurface(s, saturate(ws.weather_and_globals.x));
#endif
    // A baked brick already carries the normal distribution. Analytic
    // variation of the underlying geometry is filtered later in resolve.
    if (!is_voxel_brick && tex.variance > 0)
        s.rough = sqrt(saturate(s.rough * s.rough + min(tex.variance, 0.18)));
    if (s.anisotropy != 0.0) s.tangent = uvTangent(s.n, ddx_wp, ddy_wp, ddx_uv, ddy_uv);
}
