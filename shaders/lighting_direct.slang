import common;
#include "weather.slang"
#include "bsdf.slang"
#include "light_sampling.slang"
#include "sample_sequence.slang"
#ifdef USE_RAY_QUERY
#include "ray_query.slang"
#include "ray_coverage.slang"
#else
#include "surface_trace.slang"
#endif
#include "light_visibility.slang"
#include "light_reservoir.slang"
#include "light_screen_guide.slang"
#include "light_packet.slang"
#include "world_guide.slang"
#include "world_lights.slang"

struct LightingPush {
    uint64_t camera_bda, samples_bda, light_grid_bda, environment, filteredShadow, packets;
    uint gbuf, shadowAO, skyBrdf, ltc;
    uint outputs, motion, flags, noise;
    uint64_t queue;
    uint64_t tlas, worldGuide, previousGuide, nextGuide, cutouts;
};
[[vk::push_constant]] ConstantBuffer<LightingPush> pc;
#include "direct_brdf.slang"

struct DirectReceiver {
    float3 p,n,v,reflection,albedo;
    float metal,rough,alpha;
    uint shading,offset;
    Lobes layers;
};
bool loadReceiver(GpuCamera cam,uint64_t vis,uint2 px,out DirectReceiver s) {
    s=(DirectReceiver)0;
    float4 n=gTextures[pc.gbuf>>16].Load(int3(px,0));
    bool sggx;
    if(!unpackGbufNormal(n,s.n,s.rough,sggx,s.alpha) ||
        !reconstructWorldPosFromVis64(cam,vis,px,cam.screen_and_counts.xy,s.p))return false;
    unpackGbufAlbedo(gTextures[pc.gbuf&65535].Load(int3(px,0)),s.albedo,s.shading,s.metal);
    if(s.shading==SHADING_EMITTER)return true;
    if(s.shading!=SHADING_FOLIAGE || !sggx)s.alpha=0;
    s.v=normalize(-s.p);
    s.reflection=reflect(-s.v,s.n);
    s.layers=pixelLobes(cam,px);
    float2 uv=(float2(px)+0.5)/cam.screen_and_counts.xy;
    s.offset=lightGridOffset(uv,max(-mul(cam.view,float4(s.p,1)).z,LG_Z_NEAR));
    return true;
}
LightResponse localResponse(GpuLight l,DirectReceiver s) {
    return evalLocalLight(l,s.p,s.n,s.v,s.reflection,s.albedo,s.metal,s.rough,s.shading,s.alpha,s.layers);
}
bool castsLocalShadow(GpuLight l) {
    return (pc.flags&2u)!=0 && (uint(l.shape_params.w)&2u)!=0;
}
bool analyticOnly(GpuLight l) {
    uint kind=uint(l.dir_and_type.w+0.5);
    return kind!=3u && kind!=4u && !castsLocalShadow(l);
}
bool reaches(GpuLight l,DirectReceiver s) {
    uint kind=uint(l.dir_and_type.w+0.5);
    float3 d=localLightVector(l,kind,s.p);
    float range=max(l.pos_and_range.w,0.1);
    if(dot(d,d)>range*range)return false;
    return kind==3u || kind==4u || s.layers.subsurface>0 || s.shading==SHADING_FOLIAGE ||
        s.shading==SHADING_TOON || dot(s.n,d)>0;
}
float proposal(float3 value) {
    float energy=max(0,dot(value,float3(0.2126,0.7152,0.0722)));
    // Preserve the slope when 1+energy would round to one.
    return energy<0.001?1.442695*energy:log2(1+energy);
}
uint sampleStride() { return (pc.flags&8u)!=0?1u:2u; }

#include "mega_lights.slang"
#include "direct_signal.slang"

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint2 size=cam.screen_and_counts.xy;
    if(any(tid.xy>=size))return;
    uint64_t vis=(*(GpuVisFrameDesc*)cam.vis_frame_bda).vis64_bda;
    uint index=tid.x+size.x*tid.y;
    ((uint*)pc.environment)[index]=0;
    if(pc.samples_bda!=0)((DirectSignal*)pc.samples_bda)[index]=(DirectSignal)0;
    DirectReceiver s;
    bool valid=loadReceiver(cam,vis,tid.xy,s);
    if(!valid || s.shading==SHADING_EMITTER) {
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
            direct += combined(evalBrdfAreaNorm(
                N, V, L, L, albedo, metallic, roughness, shading,
                ndf_alpha, col, vis, 0.0, 1000.0,layers
            ));
        } else if (ltype == 6u) {
            float hemi = N.y * 0.5 + 0.5;
            direct += (1.0-layers.transmission)*(1.0-metallic)*albedo * lerp(l.shape_params.xyz, l.color_and_power.rgb, hemi) * l.color_and_power.w * 0.25;
        }
    }

    LocalLighting local=shadeLocal(cam,vis,s,tid.xy);
    direct+=local.exact+combined(local.noisy);
    if(pc.samples_bda!=0 && local.sampled)
        ((DirectSignal*)pc.samples_bda)[index]=encodeDirect(local.noisy.diffuse,local.noisy.specular,local.confidence);

    // 3. Half-Res HZB GTAO + Bent Normal + Real-Time Physical SkyLight SH + Split-Sum GGX IBL!
    float4 gtao_sample = gTextures[pc.shadowAO>>16].SampleLevel(gSamplers[3], uv, 0);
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
    float3 spec_ibl = reflectedSky(layers,albedo,metallic,NdotV,eff_rough,R,pc.skyBrdf&65535u,pc.skyBrdf>>16);
    float spec_occ = specularOcclusion(NdotV,ao,eff_rough);
    float3 diff_ao = multiBounceAo(ao, albedo);

    // Apply the receiver color only after diffuse reconstruction.
    float3 indirect = kD * env_diff * diff_ao;
    ((uint*)pc.environment)[index]=packRadiance(spec_ibl*spec_occ);

    gStorageImages[pc.outputs&65535u][tid.xy] = float4(direct, 1.0);
    gStorageImages[pc.outputs>>16][tid.xy] = float4(indirect, spec_occ);
}
