import core.common;
#include "core/weather.slang"
#include "core/bsdf.slang"
#include "sampling/metrics.slang"
#ifndef NO_LOCAL_LIGHTS
#include "sampling/sequence.slang"
#ifdef USE_RAY_QUERY
#include "raytracing/ray_query.slang"
#include "raytracing/ray_coverage.slang"
#else
#include "raytracing/surface_trace.slang"
#endif
#include "lighting/direct/light_visibility.slang"
#include "lighting/direct/light_screen_guide.slang"
#include "lighting/direct/light_packet.slang"
#include "core/lighting_exposure.slang"
#include "lighting/world_cache/world_lights.slang"
#include "lighting/direct/direct_history.slang"
#endif

// visibilityHash is the previous filtered guide on input to Generate and
// the fresh vote buffer on output from Visibility. Colors have their own lifetime.
struct LightingPush {
    uint64_t camera_bda, directSamples, light_grid_bda, environment, filteredShadow, packets;
    uint gbuf, shadowAO, skyBrdf, ltc;
    uint outputs, motion, flags, noise;
    uint64_t work; // Proposal queue in Generate/Visibility, diffuse exitance in Shade.
    uint64_t tlas, exposure, previousColors, visibilityHash, cutouts;
};
[[vk::push_constant]] ConstantBuffer<LightingPush> pc;
#include "lighting/direct/direct_receiver.slang"

#ifndef NO_LOCAL_LIGHTS
bool castsLocalShadow(GpuLight l) {
    return requiresVisibility(l,(pc.flags&2u)!=0);
}
bool reaches(GpuLight l,DirectReceiver s) {
    uint kind=uint(l.dir_and_type.w+0.5);
    float3 d=localLightVector(l,kind,s.p);
    float range=max(l.pos_and_range.w,0.1);
    if(dot(d,d)>range*range)return false;
    if(kind==3u || kind==4u || !tubeClipsHorizon(s))return true;
    if(isTubeLight(l)) {
        float halfLen=0.5*l.shape_params.y;
        float radius=max(l.shape_params.x,0.05);
        return dot(s.n,l.pos_and_range.xyz-s.p)+halfLen*abs(dot(s.n,normalize(l.dir_and_type.xyz)))>-radius;
    }
    return dot(s.n,d)>0;
}
static const uint FLAG_HAS_LOCAL_LIGHTS = 128u;
bool hasLocalLights() { return (pc.flags & FLAG_HAS_LOCAL_LIGHTS) != 0u; }
uint lightBudget() { return (pc.flags>>4)&7u; }
uint sampleStride() { return (pc.flags&8u)!=0?1u:2u; }

#include "lighting/direct/mega_lights.slang"
#endif

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint2 size=cam.screen_and_counts.xy;
    if(any(tid.xy>=size))return;
    uint64_t vis=(*(GpuVisFrameDesc*)cam.vis_frame_bda).vis64_bda;
    uint index=tid.x+size.x*tid.y;
    DirectReceiver s;
    bool valid=loadReceiver(cam,vis,tid.xy,s);
    if(!valid || s.shading==SHADING_EMITTER) {
        ((uint*)pc.environment)[index]=0;
#ifndef NO_LOCAL_LIGHTS
        if(pc.directSamples!=0)((DirectSignal*)pc.directSamples)[index]=(DirectSignal)0;
#endif
        if(pc.work!=0)((uint*)pc.work)[index]=valid?packRadiance(s.albedo):0;
        gStorageImages[pc.outputs&65535u][tid.xy]=float4(s.albedo,valid?1:0);
        gStorageImages[pc.outputs>>16][tid.xy]=float4(0,0,0,valid?1:0);
        return;
    }
    float2 uv=(float2(tid.xy)+0.5)/size;
    float3 P=s.p,N=s.n,V=s.v,R=s.reflection,albedo=s.albedo;
    float metallic=s.metal,roughness=s.rough,ndf_alpha=s.alpha;
    uint shading=s.shading;
    Lobes layers=s.layers;
    float shadowVis = 1.0;
    if(pc.filteredShadow!=0)
        shadowVis=asfloat(((uint4*)pc.filteredShadow)[index].x);
    else if ((pc.flags&1u)!=0)
        shadowVis = gTextures[pc.shadowAO&65535u].Load(int3(tid.xy, 0)).r;
    GpuLight* lights = (GpuLight*)cam.primaryLights;
    uint* grid = (uint*)pc.light_grid_bda;
    LightResponse direct=(LightResponse)0;
    direct.diffuse=s.emission;

    // 1. Global Lights (Directional Sun/Moon + SkyAmbient) from LightGrid global header!
    uint global_cnt = min(grid[LG_GLOBAL_OFFSET], (LG_GLOBAL_WORDS - 1u));
    for (uint g = 0u; g < global_cnt; ++g) {
        uint li = grid[LG_GLOBAL_OFFSET + 1u + g];
        GpuLight l = lights[li];
        uint ltype = (uint)(l.dir_and_type.w + 0.5);
        if (ltype == 0u) {
            float vis = (li == cam.primary_shadow_light_idx) ? shadowVis : 1.0;
            // Skip 4-tap transmittance/cloud lookup & BRDF on fully shadowed non-toon pixels!
            if (vis <= 0.0 && shading != SHADING_TOON) continue;
            float3 L = normalize(-l.dir_and_type.xyz);
            float3 col = (li == weather(cam).key_light)
                ? keyIlluminance(cam, P)
                : (l.color_and_power.rgb * l.color_and_power.w);
            LightResponse global=evalBrdfAreaNorm(
                N, V, L, L, albedo, metallic, roughness, shading,
                ndf_alpha, col, vis, 0.0, 1000.0,layers
            );
            direct.diffuse+=global.diffuse;
            direct.specular+=global.specular;
        } else if (ltype == 6u) {
            float hemi = N.y * 0.5 + 0.5;
            direct.diffuse += (1.0-layers.transmission)*(1.0-metallic)*albedo * lerp(l.shape_params.xyz, l.color_and_power.rgb, hemi) * l.color_and_power.w * 0.25;
        }
    }

#ifdef NO_LOCAL_LIGHTS
    if (all(tid.xy==min((tid.xy/8)*8+4,size-1))) {
        incrementCounter(viewFeedback(cam),FB_LIGHT_TILES);
    }
#else
    LocalLighting local=(LocalLighting)0;
    local.supported=true;
    if (hasLocalLights()) {
        local=shadeLocal(cam,vis,s,tid.xy);
    } else if (all(tid.xy==min((tid.xy/8)*8+4,size-1))) {
        incrementCounter(viewFeedback(cam),FB_LIGHT_TILES);
    }
    direct.diffuse+=local.exact.diffuse;
    direct.specular+=local.exact.specular;
    if(pc.directSamples!=0 && local.sampled) {
        float nv=saturate(dot(N,V));
        float3 spec=layerSpecular(layers,albedo,metallic,nv,roughness,pc.skyBrdf>>16);
        Modulation m=directFactors(albedo,metallic,spec);
        DirectSignal sample=encodeDirect(local.noisy.diffuse/m.diffuse,local.noisy.specular/m.specular,local.confidence);
        if(!local.supported)sample.quality=DIRECT_HOLE;
        ((DirectSignal*)pc.directSamples)[index]=sample;
    } else {
        if(pc.directSamples!=0)((DirectSignal*)pc.directSamples)[index]=(DirectSignal)0;
        direct.diffuse+=local.noisy.diffuse;
        direct.specular+=local.noisy.specular;
    }
#endif
    if(pc.work!=0)((uint*)pc.work)[index]=packRadiance(direct.diffuse);

    float4 gtao_sample = gTextures[pc.shadowAO>>16].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], uv, 0);
    float ao = saturate(gtao_sample.r);
    float bent_w = 0.65 * saturate(dot(N, gtao_sample.gba));
    float3 bent_raw = lerp(N, gtao_sample.gba, bent_w);
    float3 bent_n = (dot(bent_raw, bent_raw) > 1e-6) ? normalize(bent_raw) : N;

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
    float3 spec_ibl = reflectedSky(layers,albedo,metallic,NdotV,eff_rough,R,pc.skyBrdf&65535u,pc.skyBrdf>>16);
    float spec_occ = specularOcclusion(NdotV,ao,eff_rough);
    float3 diff_ao = multiBounceAo(ao, albedo);

    // Apply the receiver color only after diffuse reconstruction.
    float3 indirect = kD * env_diff * diff_ao;
    ((uint*)pc.environment)[index]=packRadiance(spec_ibl*spec_occ);

    gStorageImages[pc.outputs&65535u][tid.xy] = float4(combined(direct), 1.0);
    gStorageImages[pc.outputs>>16][tid.xy] = float4(indirect, spec_occ);
}
