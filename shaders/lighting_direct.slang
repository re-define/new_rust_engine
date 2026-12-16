import common;
#include "weather.slang"
#include "bsdf.slang"
#include "light_sampling.slang"
#ifdef USE_RAY_QUERY
#include "ray_query.slang"
#include "ray_coverage.slang"
#else
#include "surface_trace.slang"
#endif

#include "light_visibility.slang"
#include "light_reservoir.slang"
#include "world_guide.slang"
#include "world_lights.slang"

struct LightingPush {
    uint64_t camera_bda;
    uint64_t samples_bda;
    uint64_t light_grid_bda;
    uint64_t environment;
    uint64_t filteredShadow;
    uint gbuf_albedo_slot;
    uint gbuf_normal_slot;
    uint shadow_mask_slot;
    uint gtao_slot;
    uint sky_prefilter_slot;
    uint brdf_lut_slot;
    uint ltc_mat_slot;
    uint ltc_amp_slot;
    uint out_direct_slot;
    uint out_indirect_slot;
    uint motion;
    uint flags;
    uint64_t tlas;
    uint64_t worldGuide;
    uint64_t previousGuide, nextGuide,cutouts;
};

[[vk::push_constant]] ConstantBuffer<LightingPush> pc;

#include "direct_brdf.slang"

// Unshadowed analytic emitters need neither a visibility ray nor an LTC integration.
// Resolve these exactly. Reserve the sampling budget for shadows and area lights.
bool analyticOnly(GpuLight l) {
    uint kind = (uint)(l.dir_and_type.w + 0.5);
    return kind != 3u && kind != 4u && ((pc.flags&2u)==0 || (uint(l.shape_params.w) & 2u) == 0);
}

// Evaluate the current receiver, including its base, coat, emitter shape
// and transmission. Distance or emitted power alone can overlook the
// small lamp that owns a narrow highlight. Compress extreme intensities
// in the proposal only. Apply the reciprocal PDF to scene-linear radiance.
float proposal(float3 response) {
    float3 rgb = max(0, response);
    float peak = max(rgb.r,max(rgb.g,rgb.b));
    if (peak <= 0) return 0;
    float energy = max(dot(rgb,float3(0.2126,0.7152,0.0722)),0.25*peak);
    float mass = energy < 0.001 ? 1.442695*energy : log2(1.0+energy);
    return max(mass, 1e-8);
}

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint2 size=cam.screen_and_counts.xy;
    if(any(tid.xy>=size))return;
    uint64_t vis=(*(GpuVisFrameDesc*)cam.vis_frame_bda).vis64_bda;
    uint index=tid.x+size.x*tid.y;
    ((uint*)pc.environment)[index]=0;
    if(pc.samples_bda!=0)((uint*)pc.samples_bda)[index]=0;
    uint2 group=tid.xy/8;
    uint tile=group.y*((size.x+7)/8)+group.x;
    uint frame = cam.screen_and_counts.w;
    if (index == 0 && pc.nextGuide != 0) *((uint4*)pc.nextGuide) = guideStamp(cam);
    float4 alb_sh = gTextures[pc.gbuf_albedo_slot].Load(int3(tid.xy, 0));
    float4 nrm_rg = gTextures[pc.gbuf_normal_slot].Load(int3(tid.xy, 0));

    float3 N;
    float roughness;
    bool is_sggx_raw;
    float ndf_alpha;
    float3 P;
    if (!unpackGbufNormal(nrm_rg, N, roughness, is_sggx_raw, ndf_alpha)
        || !reconstructWorldPosFromVis64(cam, vis, tid.xy, size, P)) {
        gStorageImages[pc.out_direct_slot][tid.xy] = float4(0.0);
        gStorageImages[pc.out_indirect_slot][tid.xy] = float4(0.0);
        return;
    }

    float3 albedo;
    uint shading;
    float metallic;
    unpackGbufAlbedo(alb_sh, albedo, shading, metallic);
    float3 V = normalize(-P);
    float3 R = reflect(-V, N);
    // Disable geometric broadening for non-leaf materials, including bark.
    if (shading != SHADING_FOLIAGE || !is_sggx_raw) ndf_alpha = 0.0;

    if (shading == SHADING_EMITTER) {
        gStorageImages[pc.out_direct_slot][tid.xy] = float4(albedo, 1.0);
        gStorageImages[pc.out_indirect_slot][tid.xy] = float4(0.0, 0.0, 0.0, 1.0);
        return;
    }

    Lobes layers=pixelLobes(cam,tid.xy);
    uint proposalModel=layers.subsurface>0 ? SHADING_FOLIAGE : shading;
    float shadowVis = 1.0;
    if(pc.filteredShadow!=0)
        shadowVis=asfloat(((uint4*)pc.filteredShadow)[index].x);
    else if ((pc.flags&1u)!=0)
        shadowVis = gTextures[pc.shadow_mask_slot].Load(int3(tid.xy, 0)).r;
    GpuLight* lights = (GpuLight*)cam.primaryLights;
    uint* grid = (uint*)pc.light_grid_bda;
    float3 direct = float3(0.0);

    // 1. Global Lights (Directional Sun/Moon + SkyAmbient) from LightGrid global header!
    uint global_cnt = min(grid[LG_GLOBAL_OFFSET], (LG_GLOBAL_WORDS - 1u));
    for (uint g = 0u; g < global_cnt; ++g) {
        uint li = grid[LG_GLOBAL_OFFSET + 1u + g];
        GpuLight l = lights[li];
        uint ltype = (uint)(l.dir_and_type.w + 0.5);
        float3 col = l.color_and_power.rgb * l.color_and_power.w;
        if (ltype == 0u) {
            float3 L = normalize(-l.dir_and_type.xyz);
            float vis = (li == cam.primary_shadow_light_idx) ? shadowVis : 1.0;
            if(li==weather(cam).key_light) col=keyIlluminance(cam,P);
            direct += evalBrdfAreaNorm(
                N, V, L, L, albedo, metallic, roughness, shading,
                ndf_alpha, col, vis, 0.0, 1000.0,layers
            );
        } else if (ltype == 6u) {
            float hemi = N.y * 0.5 + 0.5;
            direct += (1.0-layers.transmission)*(1.0-metallic)*albedo * lerp(l.shape_params.xyz, l.color_and_power.rgb, hemi) * l.color_and_power.w * 0.25;
        }
    }

    // 2. O(k) 3D Froxel Clustered LightGrid Local Lights Lookup!
    float2 uv = (float2(tid.xy) + 0.5) / float2(size);
    float view_z = max(-mul(cam.view, float4(P, 1.0)).z, LG_Z_NEAR);
    uint c_off = lightGridOffset(uv, view_z);

    uint local_cnt = min(grid[c_off], LG_MAX_LIGHTS);
    // A froxel may intersect many light volumes even when only a few reach
    // this surface. Sample only if those survivors exceed our ray budget.
    // Compact short lists in a register. Cheap sphere and hemisphere
    // tests often prove the exact set fits the budget before sampling.
    uint mask = 0, candidates = local_cnt, costly = local_cnt;
    uint budget=pc.flags&4u; // four independent streams when enabled
    uint receiver=0;
    bool compact = local_cnt <= 32u && budget > 0;
    if (compact) {
        costly = 0;
        [loop] for (uint rank=0; rank<local_cnt; ++rank) {
            GpuLight l = lights[localLightIndex(grid,c_off,rank)];
            uint kind = uint(l.dir_and_type.w+0.5);
            float3 d = localLightVector(l,kind,P);
            float range = max(0.1,l.pos_and_range.w);
            if (dot(d,d) > range*range) continue;
            if (kind != 3u && kind != 4u && proposalModel != SHADING_FOLIAGE &&
                proposalModel != SHADING_TOON && dot(N,d) <= 0) continue;
            mask |= 1u << rank;
            if (!analyticOnly(l)) ++costly;
        }
        candidates = countbits(mask);
    }
    bool filter = budget > 0 && costly > budget;
    uint seed = mixBits(index) ^ frame;
    uint live = 0;
    LightSampleSet set = (LightSampleSet)0;
    if (filter) {
        float4 motion = gTextures[pc.motion].Load(int3(tid.xy,0));
        DominantLight best = (DominantLight)0;
        VisibilityGuide prior = readGuide(cam, pc.previousGuide, uv, motion);
        if(pc.worldGuide!=0) {
            receiver=receiverKey(cam,P,N,localRevision(cam,P));
            prior=lookupWorldGuide(cam,pc.worldGuide,receiver,prior);
        }
        [loop] for (uint j=0; j<candidates; ++j) {
            uint i = compact ? uint(firstbitlow(mask)) : j;
            mask &= mask-1u;
            uint id = localLightIndex(grid, c_off, i);
            GpuLight l = lights[id];
            float3 value = evalLocalLight(l, P, N, V, R, albedo, metallic, roughness, shading, ndf_alpha,layers);
            if (analyticOnly(l)) {
                direct += value * localBeamVisibility(cam,P,localLightVector(l,uint(l.dir_and_type.w+0.5),P));
                continue;
            }
            float m = proposal(value);
            if (m <= 0) continue;
            float guide = (uint(l.shape_params.w)&2u) != 0 ? guideWeight(prior,lightKey(l)) : 1;
            offerLight(set, best, id, m, guide, unitSample(seed ^ (0x2c1b3c6du * (i+1))));
            ++live;
        }
        finishLights(set, best, unitSample(seed ^ 0x6c8e9cf5u));
    }
    bool stochastic = live > budget;
    // One representative receiver per tile, including clipped edge tiles.
    if (all(tid.xy == min(group * 8 + 4, size - 1))) {
        uint* fb = (uint*)(*(GpuVisFrameDesc*)cam.vis_frame_bda).feedback_bda;
        InterlockedAdd(fb[FB_LIGHT_TILES], 1u);
        InterlockedAdd(fb[FB_LIGHT_CANDIDATES], local_cnt);
        if (filter) InterlockedAdd(fb[FB_LIGHT_FILTERED], 1u);
        if (stochastic) InterlockedAdd(fb[FB_LIGHT_STOCHASTIC], 1u);
    }
    float3 sampledSignal = 0;
    bool hasNoise = false;
    VisibilityGuide votes = (VisibilityGuide)0;
    uint count = filter ? min(live, budget) : candidates;
    [loop] for (uint k=0; k<count; ++k) {
        float weight = 1;
        uint lightId;
        if (filter) lightId = popLight(set, weight);
        else {
            uint i = compact ? uint(firstbitlow(mask)) : k;
            mask &= mask-1u;
            lightId = localLightIndex(grid, c_off, i);
        }
        GpuLight l = lights[lightId];
        float3 value = evalLocalLight(l, P, N, V, R, albedo, metallic, roughness, shading, ndf_alpha,layers);
        bool shadowed = (pc.flags & 2u) != 0 && (uint(l.shape_params.w) & 2u) != 0;
        if (any(value>0)) {
            value *= localBeamVisibility(cam,P,localLightVector(l,uint(l.dir_and_type.w+0.5),P));
            float visibility = localVisibility(cam,pc.tlas,pc.cutouts,vis,shadowed,l,P,N,
                seed + 0x9e3779b9u * (stochastic ? (k+1) : 0u));
            if (filter && shadowed) observeLight(votes, lightKey(l), visibility > 0);
            value *= visibility;
        }
        direct += weight * value;
        if (stochastic || (shadowed && l.shape_params.x>0)) {
            sampledSignal += weight * value;
            hasNoise = true;
        }
    }
    if (filter) {
        publishGuide(pc.nextGuide, tile, votes);
        if(pc.worldGuide!=0)stageWorldGuide(cam,pc.worldGuide,receiver,votes);
    }
    // A valid blocked sample (zero radiance) differs from an analytic pixel.
    if (pc.samples_bda != 0 && hasNoise)
        ((uint*)pc.samples_bda)[index] = min(packRadiance(sampledSignal),0xfffffffeu) + 1u;

    // 3. Half-Res HZB GTAO + Bent Normal + Real-Time Physical SkyLight SH + Split-Sum GGX IBL!
    float4 gtao_sample = gTextures[pc.gtao_slot].SampleLevel(gSamplers[3], uv, 0);
    float ao = saturate(gtao_sample.r);
    float3 bent_n = normalize(lerp(N, gtao_sample.gba, 0.65));

    float3 env_diff = evalSkyLightSH(cam.skySh, bent_n);
    if (ndf_alpha > 0.0) {
        // Exact analytical spherical average of L2 SH irradiance is DC band `sh[0] * Y_00`!
        float3 iso_sh = max(((float4*)cam.skySh)[0].rgb * 0.282095, float3(0.008, 0.010, 0.016));
        env_diff = lerp(env_diff, iso_sh, saturate(ndf_alpha * 0.35));
    }

    float NdotV = max(dot(N, V), 0.004);
    float eff_rough = ndf_alpha > 0.0 ? sqrt(saturate(roughness * roughness + ndf_alpha * 0.35)) : roughness;
    float3 F0 = baseF0(layers,albedo,metallic);
    float3 F = F0 + (max(float3(1.0 - eff_rough), F0) - F0) * pow(saturate(1.0 - NdotV), 5.0);
    float3 kD = (1.0-F)*(1.0-metallic)*(1.0-layers.transmission)*coatTransmission(layers,NdotV);
    float3 spec_ibl = reflectedSky(layers,albedo,metallic,NdotV,eff_rough,R,pc.sky_prefilter_slot,pc.brdf_lut_slot);
    float spec_occ = specularOcclusion(NdotV,ao,eff_rough);
    float3 diff_ao = multiBounceAo(ao, albedo);

    // Apply the receiver color only after diffuse reconstruction.
    float3 indirect = kD * env_diff * diff_ao;
    ((uint*)pc.environment)[index]=packRadiance(spec_ibl*spec_occ);

    gStorageImages[pc.out_direct_slot][tid.xy] = float4(direct, 1.0);
    gStorageImages[pc.out_indirect_slot][tid.xy] = float4(indirect, spec_occ);
}
