// Modular Lighting Pass: Direct Physical Lights (7 light kinds from Light Entities)
// + Indirect Sky/Ground GI + Multi-Scattering IBL + PBR / Toon / Foliage / Emitter BRDFs.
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

float3 evalBrdf(
    float3 N, float3 V, float3 L,
    float3 albedo, float metallic, float roughness, uint shading,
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
        // Double-sided thin leaf diffuse + transmitted back-scatter translucency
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

    if (dot(nrm_rg.xyz, nrm_rg.xyz) < 0.01) {
        gStorageImages[pc.out_direct_slot][tid.xy] = float4(0.0);
        gStorageImages[pc.out_indirect_slot][tid.xy] = float4(0.0);
        return;
    }

    float3 albedo = alb_sh.rgb;
    uint shading = (uint)(alb_sh.a * 8.0);
    float3 N = normalize(nrm_rg.xyz);
    float roughness = nrm_rg.a;
    float3 P = pos_mt.xyz; // camera-relative, so camera is at (0,0,0)
    float metallic = pos_mt.a;
    float3 V = normalize(-P);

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
            // Directional (slot 0 = primary sun/moon shadowed by ShadowMaskSlot)
            float3 L = normalize(-l.dir_and_type.xyz);
            float vis = (i == 0u) ? shadowVis : 1.0;
            direct += evalBrdf(N, V, L, albedo, metallic, roughness, shading, col, vis);
        } else if (ltype == 1u || ltype == 2u || ltype == 3u || ltype == 4u || ltype == 5u) {
            // Point / Sphere / Spot / Area finite lights
            float3 toL = l.pos_and_range.xyz - P;
            float dist2 = dot(toL, toL);
            float range = max(l.pos_and_range.w, 0.1);
            if (dist2 > range * range) continue;
            float dist = sqrt(max(dist2, 1e-4));
            float3 L = toL / dist;
            float smoothWin = saturate(1.0 - pow(dist / range, 4.0));
            float atten = (smoothWin * smoothWin) / (dist2 + 1.0);

            if (ltype == 2u) {
                // Spot cone attenuation
                float cosA = dot(-L, normalize(l.dir_and_type.xyz));
                float spot = smoothstep(l.shape_params.z, l.shape_params.y, cosA);
                atten *= spot;
            } else if (ltype == 3u || ltype == 4u) {
                // RectArea / DiskArea directional half-space + area boost
                float3 emitN = normalize(l.dir_and_type.xyz);
                float facing = dot(-L, emitN);
                float side = (l.shape_params.w > 0.5) ? abs(facing) : saturate(facing);
                float areaBoost = 1.0 + 0.35 * max(l.shape_params.x, 0.5);
                atten *= saturate(side * 1.35 + 0.15) * areaBoost;
            } else if (ltype == 5u) {
                // TubeArea closest-point-on-segment evaluation along aim axis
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
            direct += evalBrdf(N, V, L, albedo, metallic, roughness, shading, col * atten, 1.0);
        } else if (ltype == 6u) {
            // Hemisphere fill
            float hemi = N.y * 0.5 + 0.5;
            direct += albedo * lerp(l.shape_params.xyz, l.color_and_power.rgb, hemi) * l.color_and_power.w * 0.25;
        }
    }

    // Indirect GI + Multi-Scattering Sky/Studio IBL
    float3 sunDir = cam.sun_dir_and_hour.xyz;
    float3 moonDir = cam.moon_dir_and_wind.xyz;
    float hour = cam.sun_dir_and_hour.w;
    float iblScale = exp2(cam.sky_and_exposure.w) * 0.55;

    float3 R = reflect(-V, N);
    float3 skyDiff = evalCelestialSky(normalize(lerp(N, float3(0, 1, 0), 0.35)), sunDir, moonDir, hour, false);
    float3 groundBounce = float3(0.14, 0.13, 0.10) * smoothstep(-0.15, 0.3, sunDir.y) + float3(0.02, 0.03, 0.05);
    float3 envDiff = lerp(groundBounce, skyDiff, saturate(N.y * 0.5 + 0.5));
    float3 envSpec = evalCelestialSky(R, sunDir, moonDir, hour, false);

    float NdotV = max(dot(N, V), 0.001);
    float3 F0 = lerp(float3(0.04), albedo, metallic);
    float3 F = F0 + (max(float3(1.0 - roughness), F0) - F0) * pow(saturate(1.0 - NdotV), 5.0);
    float3 kD = (1.0 - F) * (1.0 - metallic);
    float3 indirect = (kD * albedo * envDiff + F * envSpec * lerp(1.0, 0.28, roughness)) * iblScale;

    // Subtle ground-height cavity AO to ground columns & statues cleanly
    float worldY = P.y + cam.camera_world_pos.y;
    float cavityAo = lerp(0.72, 1.0, saturate((worldY + 0.3) * 0.45));
    indirect *= cavityAo;

    gStorageImages[pc.out_direct_slot][tid.xy] = float4(direct, 1.0);
    gStorageImages[pc.out_indirect_slot][tid.xy] = float4(indirect, 1.0);
}
