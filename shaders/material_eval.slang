// One authored surface for raster gradients and secondary ray cones. The
// compiler specializes shading for raster bins; traced hits select at run time.
#include "surface.slang"
float hash21(int2 p) {
    uint2 q = uint2(p) * uint2(1597334677u, 3812015801u);
    uint n = (q.x ^ q.y) * 1597334677u;
    n = (n ^ (n >> 16u)) * 0x45d9f3bu;
    n ^= (n >> 16u);
    return float(n & 0x00FFFFFFu) * (1.0 / 16777216.0);
}

float vnoise2(float2 p) {
    float2 fl = floor(p);
    int2 i = int2(fl);
    float2 f = saturate(p - fl);
    f = f * f * (3.0 - 2.0 * f);
    float a = hash21(i);
    float b = hash21(i + int2(1, 0));
    float c = hash21(i + int2(0, 1));
    float d = hash21(i + int2(1, 1));
    return lerp(lerp(a, b, f.x), lerp(c, d, f.x), f.y);
}

float fbm2(float2 p) {
    float v = 0.0;
    float a = 0.5;
    for (int k = 0; k < 4; ++k) {
        v += a * vnoise2(p);
        p = p * 2.03 + float2(17.1, 31.7);
        a *= 0.5;
    }
    return v;
}

float3 perturbNormalAnalytic(float3 N, float3 dp1, float3 dp2, float2 duv1, float2 duv2, float3 mapN) {
    float3 dp2perp = cross(dp2, N);
    float3 dp1perp = cross(N, dp1);
    float3 T = dp2perp * duv1.x + dp1perp * duv2.x;
    float3 B = dp2perp * duv1.y + dp1perp * duv2.y;
    float max_len = max(dot(T, T), dot(B, B));
    if (max_len < 1e-10) return N;
    float invmax = rsqrt(max_len);
    return normalize(T * (mapN.x * invmax) + B * (mapN.y * invmax) + N * mapN.z);
}


float3 uvTangent(float3 n, float3 dx, float3 dy, float2 du, float2 dv) {
    float3 tangent = (dx*dv.y-dy*du.y) * (du.x*dv.y-du.y*dv.x<0 ? -1.0 : 1.0);
    float3 axis = abs(n.y)<0.99 ? float3(0,1,0) : float3(1,0,0);
    return unitOr(tangent-n*dot(n,tangent),normalize(cross(axis,n)));
}

void evaluateSurface<let MODEL : uint>(GpuCamera cam, GpuVisFrameDesc vf, GpuMaterial mat, uint dynamicShading,
    float3 toView, float3 ddx_wp, float3 ddy_wp, float2 ddx_uv, float2 ddy_uv,
    uint2 px, bool is_voxel_brick, float vox_ao, float vox_cls,
    float3 pal_albedo, float2 pal_rm, inout SurfaceData s) {
    uint SHADING_BIN=MODEL<MATERIAL_BIN_COUNT ? MODEL : dynamicShading;
    GpuWorldSurfaceParams ws = *(GpuWorldSurfaceParams*)vf.world_surface_bda;
    uint frame_idx = cam.screen_and_counts.w;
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

    if (SHADING_BIN == SHADING_TERRAIN) {
        if ((mat_flags & MAT_FLAG_TRIPLANAR_LAYERS) != 0u) {
            float3 tw = pow(abs(wn), float3(4.0, 4.0, 4.0));
            tw /= max(tw.x + tw.y + tw.z, 1e-4);
            float base_scale   = ws.triplanar_scales.x;
            float ground_scale = ws.triplanar_scales.y;
            float coat_scale   = ws.triplanar_scales.z;
            float strata_scale = ws.triplanar_scales.w;

            float3 base_col = (mat.tex_slots.x != 0xFFFFFFFFu)
                ? vtSampleTriplanarGrad(vf, cam, mat.tex_slots.x, abs_wp, ddx_wp, ddy_wp, tw, base_scale, px, frame_idx, svt_mip_bias, 3u)
                : float3(0.26, 0.27, 0.30);
            float3 coat_col = (mat.extra_slots.x != 0xFFFFFFFFu)
                ? vtSampleTriplanarGrad(vf, cam, mat.extra_slots.x, abs_wp, ddx_wp, ddy_wp, tw, coat_scale, px, frame_idx, svt_mip_bias, 4u)
                : float3(0.86, 0.89, 0.94);
            float3 strata_col = (mat.extra_slots.y != 0xFFFFFFFFu)
                ? vtSampleTriplanarGrad(vf, cam, mat.extra_slots.y, abs_wp, ddx_wp, ddy_wp, tw, strata_scale, px, frame_idx, svt_mip_bias, 5u)
                : base_col;
            float3 ground_col = (mat.extra_slots.z != 0xFFFFFFFFu)
                ? vtSampleTriplanarGrad(vf, cam, mat.extra_slots.z, abs_wp, ddx_wp, ddy_wp, tw, ground_scale, px, frame_idx, svt_mip_bias, 6u)
                : base_col;

            float macro_n = fbm2(abs_wp.xz * 0.0042 + float2(3.1, 7.4));
            float detail_n = fbm2(abs_wp.xz * 0.028 + float2(abs_wp.y * 0.015, 0.0));
            float strata_n = sin(abs_wp.y * 0.085 + macro_n * 5.2) * 0.5 + 0.5;

            float steep_mask = smoothstep(ws.strata_mask_params.z, ws.strata_mask_params.w, 1.0 - wn.y);
            float strata_mask = steep_mask
                * smoothstep(0.32, 0.68, macro_n * 0.65 + strata_n * 0.35)
                * smoothstep(ws.strata_mask_params.x, ws.strata_mask_params.y, abs_wp.y)
                * saturate(ws.strata_tint_strength.w);
            float3 rock_albedo = lerp(base_col * 0.72, strata_col * ws.strata_tint_strength.rgb, strata_mask);

            float slope_flat = smoothstep(ws.ground_mask_params.z, ws.ground_mask_params.w, wn.y);
            float ground_mask = slope_flat
                * (1.0 - smoothstep(ws.ground_mask_params.x, ws.ground_mask_params.y, abs_wp.y));
            float3 blended = lerp(rock_albedo, ground_col * ws.ground_tint_prop_alt.rgb, ground_mask * 0.85);

            // Sample terrain ORM triplanarly when authored (R=AO, G=Roughness, B=Metallic)
            if (mat.tex_slots.w != 0xFFFFFFFFu) {
                float4 orm = vtSampleTriplanarLinearGrad(vf, cam, mat.tex_slots.w, abs_wp, ddx_wp, ddy_wp, tw, base_scale, px, frame_idx, svt_mip_bias, 8u);
                blended *= lerp(1.0, orm.r, 0.55);
                roughness = clamp(roughness * orm.g, 0.10, 0.98);
                metallic = saturate(metallic * orm.b);
            }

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

            albedo = lerp(blended, coat_col * ws.coat_tint_rough.rgb, coat_mask) * albedo;
            roughness = lerp(lerp(roughness, 0.72, strata_mask), ws.coat_tint_rough.w, coat_mask);

            if (mat.tex_slots.z != 0xFFFFFFFFu) {
                float n_str = lerp(ws.coat_altitude.w, 0.24, coat_mask);
                wn = vtSampleTriplanarNormalGrad(vf, cam, mat.tex_slots.z, abs_wp, ddx_wp, ddy_wp, wn, tw, base_scale, n_str, px, frame_idx, svt_mip_bias, 7u);
            }
        } else {
            if (mat.tex_slots.x != 0xFFFFFFFFu) {
                albedo *= vtSampleColorGrad(vf, cam, mat.tex_slots.x, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias).rgb;
            }
            if (mat.tex_slots.w != 0xFFFFFFFFu) {
                float4 orm = vtSampleLinearGrad(vf, cam, mat.tex_slots.w, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias);
                albedo *= lerp(1.0, orm.r, 0.65);
                roughness = clamp(roughness * orm.g, 0.08, 0.98);
                metallic = saturate(metallic * orm.b);
            }
            if (mat.tex_slots.z != 0xFFFFFFFFu && !is_voxel_brick) {
                float3 nmap = vtSampleNormalGrad(vf, cam, mat.tex_slots.z, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias);
                wn = perturbNormalAnalytic(wn, ddx_wp, ddy_wp, ddx_uv, ddy_uv, nmap);
            }
        }
    } else if (SHADING_BIN == SHADING_FOLIAGE) {
        if ((mat_flags & MAT_FLAG_VERTEX_PALETTE) != 0u) {
            float ao_v = is_voxel_brick ? vox_ao : clamp(uv.x, 0.22, 1.0);
            float cls_v = is_voxel_brick ? vox_cls : saturate(uv.y);
            float3 secondary_c = mat.custom_vec0.rgb;
            float3 primary_c = albedo;
            float3 tip_c = lerp(primary_c * 1.20, mat.custom_vec1.rgb, saturate(mat.custom_vec0.w));
            float3 col = (cls_v < 0.25) ? secondary_c : lerp(primary_c, tip_c, smoothstep(0.74, 0.98, cls_v));
            float var_str = saturate(mat.custom_vec1.w);
            float var_n = (1.0 - 0.5 * var_str) + var_str * vnoise2(abs_wp.xz * 0.045);
            albedo = col * ao_v * var_n;
            roughness = lerp(roughness, max(roughness * 0.65, 0.35), smoothstep(0.74, 0.98, cls_v));
            metallic = 0.0;
        } else {
            if (mat.tex_slots.x != 0xFFFFFFFFu) {
                albedo *= vtSampleColorGrad(vf, cam, mat.tex_slots.x, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias).rgb;
            }
            if (mat.tex_slots.w != 0xFFFFFFFFu) {
                float4 orm = vtSampleLinearGrad(vf, cam, mat.tex_slots.w, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias);
                albedo *= lerp(1.0, orm.r, 0.65);
                roughness = clamp(roughness * orm.g, 0.08, 0.98);
            }
            // Evaluate generic top-coat from un-perturbed geometric normal BEFORE normal map so
            // Triangle Meshlets and SGGX Voxel Bricks receive identical coat dusting across the LOD seam!
            float geo_ny = wn.y;
            if (mat.tex_slots.z != 0xFFFFFFFFu && !is_voxel_brick) {
                float3 nmap = vtSampleNormalGrad(vf, cam, mat.tex_slots.z, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias);
                wn = perturbNormalAnalytic(wn, ddx_wp, ddy_wp, ddx_uv, ddy_uv, nmap);
            }
            float coat_cov = saturate(ws.coat_altitude.z * mat.emissive_and_coat.w);
            if ((mat_flags & MAT_FLAG_TOP_COAT) != 0u && coat_cov > 0.001) {
                float coat_alt = smoothstep(ws.coat_altitude.x * 0.7, ws.coat_altitude.y * 0.55, abs_wp.y);
                float coat_n = vnoise2(abs_wp.xz * 0.09 + float2(abs_wp.y * 0.14, 0.0));
                float coat_w = coat_alt * smoothstep(0.42, 0.85, geo_ny + (coat_n - 0.5) * 0.28) * coat_cov;
                albedo = lerp(albedo, ws.coat_tint_rough.rgb * 0.88, saturate(coat_w * 0.55));
                roughness = lerp(roughness, ws.coat_tint_rough.w, saturate(coat_w * 0.55));
            }
        }
    } else if (SHADING_BIN == SHADING_WATER) {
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
    } else if (SHADING_BIN == SHADING_EMITTER) {
        if (mat.tex_slots.x != 0xFFFFFFFFu) {
            albedo *= vtSampleColorGrad(vf, cam, mat.tex_slots.x, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias).rgb;
        }
    } else {
        // `SHADING_PBR` or `SHADING_TOON`
        if ((mat_flags & MAT_FLAG_UV_LUT) != 0u && mat.tex_slots.y != 0xFFFFFFFFu && !is_voxel_brick) {
            albedo *= pal_albedo;
            roughness = clamp(pal_rm.x, 0.06, 0.98);
            metallic = saturate(pal_rm.y);
        } else {
            if (mat.tex_slots.x != 0xFFFFFFFFu) {
                albedo *= vtSampleColorGrad(vf, cam, mat.tex_slots.x, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias).rgb;
            }
            // AO comes from the same authored material on either side of the cut.
            if (mat.tex_slots.w != 0xFFFFFFFFu) {
                float4 orm = vtSampleLinearGrad(vf, cam, mat.tex_slots.w, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias);
                albedo *= lerp(1.0, orm.r, 0.65);
                roughness = clamp(roughness * orm.g, 0.08, 0.98);
                metallic = saturate(metallic * orm.b);
            }
            if (mat.tex_slots.z != 0xFFFFFFFFu && !is_voxel_brick) {
                float3 nmap = vtSampleNormalGrad(vf, cam, mat.tex_slots.z, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias);
                wn = perturbNormalAnalytic(wn, ddx_wp, ddy_wp, ddx_uv, ddy_uv, nmap);
            }
            float coat_cov = saturate(ws.coat_altitude.z * mat.emissive_and_coat.w);
            if (SHADING_BIN == SHADING_PBR && (mat_flags & MAT_FLAG_TOP_COAT) != 0u && coat_cov > 0.001) {
                float top_coat = smoothstep(0.64, 0.88, wn.y)
                    * smoothstep(ws.ground_tint_prop_alt.w, ws.weather_and_globals.y, abs_wp.y)
                    * coat_cov;
                albedo = lerp(albedo, ws.coat_tint_rough.rgb * 0.94, top_coat * 0.72);
                roughness = lerp(roughness, ws.coat_tint_rough.w, top_coat * 0.72);
            }
        }
    }
    s.base = albedo;
    s.rough = roughness;

    s.n = wn;
    s.metal = metallic;
    if (mat.program!=0) {
        MaterialValues v = (MaterialValues)0;
        v.base = float4(albedo,s.opacity);
        v.emission = float4(s.emission,0);
        v.properties = float4(roughness,metallic,0,0);
        v.uv = uv;
        v.coverage = mat.base_color.w;
        v.albedo = 1;
        v.orm = 1;
        v.detail = 1;
        if ((mat.texture_mask&1)!=0 && mat.tex_slots.x!=0xffffffffu)
            v.albedo = vtSampleColorGrad(vf,cam,mat.tex_slots.x,uv,ddx_uv,ddy_uv,px,frame_idx,svt_mip_bias);
        if ((mat.texture_mask&2)!=0 && mat.tex_slots.w!=0xffffffffu)
            v.orm = vtSampleLinearGrad(vf,cam,mat.tex_slots.w,uv,ddx_uv,ddy_uv,px,frame_idx,svt_mip_bias);
        if ((mat.texture_mask&4)!=0 && mat.extra_slots.x!=0xffffffffu)
            v.detail = vtSampleColorGrad(vf,cam,mat.extra_slots.x,uv,ddx_uv,ddy_uv,px,frame_idx,svt_mip_bias);
        if (mat.visibility_offset!=0 && mat.tex_slots.x!=0xffffffffu)
            v.coverage *= vtSampleAlpha(cam,vf.vt_table_bda,mat.tex_slots.x,uv);
        runMaterial(mat.program,mat.parameter,v);
        s.base = saturate(v.base.rgb);
        s.emission = clamp(v.emission.rgb,0.0,65504.0);
        s.rough = clamp(v.properties.x,0.06,0.99);
        s.metal = saturate(v.properties.y);
        s.opacity = v.coverage;
    }
    finishSurface(s,saturate(ws.weather_and_globals.x));
    if (s.anisotropy!=0.0) s.tangent = uvTangent(s.n,ddx_wp,ddy_wp,ddx_uv,ddy_uv);
}
