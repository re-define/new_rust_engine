// Modular Lighting Pass: Direct Physical Lights (7 light kinds from Light Entities)
// + Indirect Sky/Ground GI + Multi-Scattering IBL + PBR / Toon / Foliage / Emitter BRDFs
// + Official UE Analytic SGGX Microflake Voxel Foliage Shading (`ShadingModels.ush:851-941`)!
import common;

struct LightingPush {
    uint64_t camera_bda;
    uint64_t lights_bda;
    uint gbuf_albedo_slot;
    uint gbuf_normal_slot;
    uint gbuf_pos_slot;
    uint shadow_mask_slot;
    uint out_direct_slot;
    uint out_indirect_slot;
    uint width;
    uint height;
};

[[vk::push_constant]] ConstantBuffer<LightingPush> pc;

float distributionGGX(float NdotH, float rough) {
    float a = rough * rough;
    float a2 = a * a;
    float d = NdotH * NdotH * (a2 - 1.0) + 1.0;
    return a2 / max(3.14159265 * d * d, 1e-5);
}

float distributionGGXAlpha2(float NdotH, float a2) {
    float d = (NdotH * a2 - NdotH) * NdotH + 1.0;
    return a2 / max(3.14159265 * d * d, 1e-5);
}

float geometrySmith(float NdotV, float NdotL, float rough) {
    float r = rough + 1.0;
    float k = (r * r) / 8.0;
    float gv = NdotV / (NdotV * (1.0 - k) + k);
    float gl = NdotL / (NdotL * (1.0 - k) + k);
    return gv * gl;
}

float3 fresnelSchlick(float cosTheta, float3 F0) {
    return F0 + (1.0 - F0) * pow(saturate(1.0 - cosTheta), 5.0);
}

/// Official UE Analytic SGGX Microflake Two-Sided Foliage BRDF (`ShadingModels.ush:851-941`):
/// seamlessly matches distant conifer voxel NDF shading with close-up 3D botanical needle triangles!
float3 evalSggxFoliageBrdf(
    float3 N, float3 V, float3 L,
    float3 albedo, float roughness, float ndf_alpha,
    float3 lightCol, float shadowVis
) {
    float NoL = dot(N, L);
    float NoV = dot(N, V);
    float VoL = dot(V, L);
    float inv_len_h = rsqrt(max(2.0 + 2.0 * VoL, 1e-4));
    float NoH = saturate((NoL + NoV) * inv_len_h);
    float VoH = saturate(inv_len_h + inv_len_h * VoL);

    float geo_a = clamp(ndf_alpha, 0.02, 0.98);
    geo_a = (geo_a > 0.5) ? (1.0 / max(2.0 - 2.0 * geo_a, 0.04)) : (2.0 * geo_a);
    float geo_a2 = geo_a * geo_a;
    float geo_area = sggxSurfaceArea(geo_a2);

    float3x3 t2w = buildTangentBasis(N);
    float3 tv = mul(t2w, V);
    float3 tl = mul(t2w, L);
    float3 sphere_scale = float3(geo_a, geo_a, 1.0);
    float3 sv = normalize(tv * sphere_scale);
    float3 sl = normalize(tl * sphere_scale);
    float sphere_vol = dot(sv, sl);

    float v_nov = sggxProjectedArea(geo_a2, NoV) * 2.0 / max(geo_area, 1e-4);
    float v_nol = sggxProjectedArea(geo_a2, NoL) * 2.0 / max(geo_area, 1e-4);
    float diff_nol = v_nol * sggxDiffuse(sphere_vol) * lerp(1.5707963, 2.0, saturate(geo_a));
    float3 diffuse = (albedo / 3.14159265) * diff_nol;

    // Energy-conserving specular via UE `SGGX_Convolve(Geo_a2, Mat_a2)`!
    float mat_a2 = pow(roughness, 4.0);
    float spec_a2 = sggxConvolve(geo_a2, mat_a2);
    float D = distributionGGXAlpha2(NoH, spec_a2);
    float vis_v = diff_nol * sggxProjectedArea(spec_a2, NoV);
    float vis_l = v_nov * sggxProjectedArea(spec_a2, NoL);
    float vis = 0.5 / max(vis_v + vis_l, 1e-3);
    float3 F = fresnelSchlick(VoH, float3(0.035, 0.035, 0.035));
    float3 spec = (diff_nol * D * vis) * F;

    // Backlit subsurface needle transmission (`ShadingModels.ush:929-940`)
    float inv_nol = saturate((-0.6 * sphere_vol + 0.5) / 2.25);
    float scatter = distributionGGXAlpha2(saturate(-VoL), 0.36) * 0.28;
    float3 trans = albedo * float3(0.55, 0.72, 0.32) * (inv_nol * scatter);

    return (diffuse + spec + trans) * lightCol * shadowVis;
}

float3 evalBrdf(
    float3 N, float3 V, float3 L,
    float3 albedo, float metallic, float roughness, uint shading,
    bool is_sggx, float ndf_alpha,
    float3 lightCol, float shadowVis
) {
    float rawNdotL = dot(N, L);
    if (shading == SHADING_TOON) {
        float lit = smoothstep(0.02, 0.14, rawNdotL) * shadowVis;
        float band = lerp(0.28, 1.0, lit);
        float3 H = normalize(V + L);
        float spec = smoothstep(0.86, 0.94, dot(N, H)) * (1.0 - roughness) * 0.28 * shadowVis;
        float rim = pow(saturate(1.0 - max(dot(N, V), 0.0)), 3.2) * 0.14;
        return (albedo * (band * 0.52) + float3(spec + rim)) * lightCol;
    }
    if (shading == SHADING_FOLIAGE) {
        if (is_sggx) {
            return evalSggxFoliageBrdf(N, V, L, albedo, roughness, ndf_alpha, lightCol, shadowVis);
        }
        float NdotL = max(rawNdotL, 0.0);
        float back = saturate(-rawNdotL) * 0.45;
        float3 diff = albedo / 3.14159265;
        float3 H = normalize(V + L);
        float spec = pow(max(dot(N, H), 0.0), 24.0) * 0.12 * NdotL;
        return (diff * (NdotL + back) + spec) * lightCol * shadowVis;
    }

    float NdotL = max(rawNdotL, 0.0);
    if (NdotL <= 1e-4) return float3(0.0);
    float NdotV = max(dot(N, V), 0.001);
    float3 H = normalize(V + L);
    float NdotH = max(dot(N, H), 0.0);
    float HdotV = max(dot(H, V), 0.0);

    float3 F0 = lerp(float3(0.04), albedo, metallic);
    float D = distributionGGX(NdotH, roughness);
    float G = geometrySmith(NdotV, NdotL, roughness);
    float3 F = fresnelSchlick(HdotV, F0);

    float3 kD = (1.0 - F) * (1.0 - metallic);
    float3 spec = (D * G * F) / max(4.0 * NdotV * NdotL, 1e-4);
    return (kD * albedo / 3.14159265 + spec) * lightCol * NdotL * shadowVis;
}

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;

    float4 alb_sh = gTextures[pc.gbuf_albedo_slot].Load(int3(tid.xy, 0));
    float4 nrm_rg = gTextures[pc.gbuf_normal_slot].Load(int3(tid.xy, 0));
    float4 pos_mt = gTextures[pc.gbuf_pos_slot].Load(int3(tid.xy, 0));

    float nrm_len2 = dot(nrm_rg.xyz, nrm_rg.xyz);
    if (nrm_len2 < 0.01) {
        gStorageImages[pc.out_direct_slot][tid.xy] = float4(0.0);
        gStorageImages[pc.out_indirect_slot][tid.xy] = float4(0.0);
        return;
    }

    float nrm_len = sqrt(nrm_len2);
    float3 albedo = alb_sh.rgb;
    uint shading = (uint)(alb_sh.a * 8.0);
    float3 N = nrm_rg.xyz / max(nrm_len, 1e-4);
    float roughness = nrm_rg.a;
    float3 P = pos_mt.xyz;
    float metallic = pos_mt.a;
    float3 V = normalize(-P);

    // Decode UE SGGX Normal Distribution spread from `GBuf_Normal.xyz` length for Voxel Foliage!
    bool is_sggx = (shading == SHADING_FOLIAGE) && (nrm_len < 0.985);
    float ndf_alpha = is_sggx ? saturate((0.98 - nrm_len) / (0.98 - 0.18)) : 0.0;

    if (shading == SHADING_EMITTER) {
        gStorageImages[pc.out_direct_slot][tid.xy] = float4(albedo, 1.0);
        gStorageImages[pc.out_indirect_slot][tid.xy] = float4(0.0, 0.0, 0.0, 1.0);
        return;
    }

    float shadowVis = gTextures[pc.shadow_mask_slot].Load(int3(tid.xy, 0)).r;
    uint lightCount = cam.screen_and_counts.z;
    GpuLight* lights = (GpuLight*)pc.lights_bda;

    float3 direct = float3(0.0);
    for (uint i = 0; i < lightCount; ++i) {
        GpuLight l = lights[i];
        uint ltype = (uint)(l.dir_and_type.w + 0.5);
        float3 col = l.color_and_power.rgb * l.color_and_power.w;

        if (ltype == 0u) {
            float3 L = normalize(-l.dir_and_type.xyz);
            float vis = (i == 0u) ? shadowVis : 1.0;
            direct += evalBrdf(N, V, L, albedo, metallic, roughness, shading, is_sggx, ndf_alpha, col, vis);
        } else if (ltype == 1u || ltype == 2u || ltype == 3u || ltype == 4u || ltype == 5u) {
            float3 toL = l.pos_and_range.xyz - P;
            float dist2 = dot(toL, toL);
            float range = max(l.pos_and_range.w, 0.1);
            if (dist2 > range * range) continue;
            float dist = sqrt(max(dist2, 1e-4));
            float3 L = toL / dist;
            float smoothWin = saturate(1.0 - pow(dist / range, 4.0));
            float atten = (smoothWin * smoothWin) / (dist2 + 1.0);

            if (ltype == 2u) {
                float cosA = dot(-L, normalize(l.dir_and_type.xyz));
                float spot = smoothstep(l.shape_params.z, l.shape_params.y, cosA);
                atten *= spot;
            } else if (ltype == 3u || ltype == 4u) {
                float3 emitN = normalize(l.dir_and_type.xyz);
                float facing = dot(-L, emitN);
                float side = (l.shape_params.w > 0.5) ? abs(facing) : saturate(facing);
                float areaBoost = 1.0 + 0.35 * max(l.shape_params.x, 0.5);
                atten *= saturate(side * 1.35 + 0.15) * areaBoost;
            } else if (ltype == 5u) {
                float3 axis = normalize(l.dir_and_type.xyz);
                float halfLen = 0.5 * max(l.shape_params.y, 0.5);
                float proj = clamp(dot(P - l.pos_and_range.xyz, axis), -halfLen, halfLen);
                float3 closest = l.pos_and_range.xyz + axis * proj;
                float3 toTube = closest - P;
                float td2 = dot(toTube, toTube);
                float td = sqrt(max(td2, 1e-4));
                L = toTube / td;
                float sw = saturate(1.0 - pow(td / range, 4.0));
                atten = (sw * sw) / (td2 + 0.65);
            }
            direct += evalBrdf(N, V, L, albedo, metallic, roughness, shading, is_sggx, ndf_alpha, col * atten, 1.0);
        } else if (ltype == 6u) {
            float hemi = N.y * 0.5 + 0.5;
            direct += albedo * lerp(l.shape_params.xyz, l.color_and_power.rgb, hemi) * l.color_and_power.w * 0.25;
        }
    }

    // Indirect GI + Multi-Scattering Sky/Studio IBL (with SGGX isotropic ambient hemisphere blend for voxels!)
    float3 sunDir = cam.sun_dir_and_hour.xyz;
    float3 moonDir = cam.moon_dir_and_wind.xyz;
    float hour = cam.sun_dir_and_hour.w;
    float iblScale = exp2(cam.sky_and_exposure.w) * 0.55;

    float3 R = reflect(-V, N);
    float3 skyDiff = evalCelestialSky(normalize(lerp(N, float3(0, 1, 0), is_sggx ? 0.55 : 0.35)), sunDir, moonDir, hour, false);
    float3 groundBounce = float3(0.14, 0.13, 0.10) * smoothstep(-0.15, 0.3, sunDir.y) + float3(0.02, 0.03, 0.05);
    float hemi_t = is_sggx ? lerp(saturate(N.y * 0.5 + 0.5), 0.55, saturate(ndf_alpha * 1.4)) : saturate(N.y * 0.5 + 0.5);
    float3 envDiff = lerp(groundBounce, skyDiff, hemi_t);
    float3 envSpec = evalCelestialSky(R, sunDir, moonDir, hour, false);

    float NdotV = max(dot(N, V), 0.001);
    float eff_rough = is_sggx ? sqrt(saturate(roughness * roughness + ndf_alpha * 0.35)) : roughness;
    float3 F0 = lerp(float3(0.04), albedo, metallic);
    float3 F = F0 + (max(float3(1.0 - eff_rough), F0) - F0) * pow(saturate(1.0 - NdotV), 5.0);
    float3 kD = (1.0 - F) * (1.0 - metallic);
    float3 indirect = (kD * albedo * envDiff + F * envSpec * lerp(1.0, 0.28, eff_rough)) * iblScale;

    float worldY = P.y + cam.camera_world_pos.y;
    float cavityAo = lerp(0.72, 1.0, saturate((worldY + 0.3) * 0.45));
    indirect *= cavityAo;

    gStorageImages[pc.out_direct_slot][tid.xy] = float4(direct, 1.0);
    gStorageImages[pc.out_indirect_slot][tid.xy] = float4(indirect, 1.0);
}
