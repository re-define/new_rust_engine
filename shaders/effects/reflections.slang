// The sampled source is the lit frame before reflections. Keep
// misses distinct from black hits so a dark occluder can replace bright sky.
import core.common;
#include "core/bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "sampling/distribution.slang"
#include "effects/reflections_common.slang"

SpecularHit incoming(GpuCamera cam, uint2 pixel, float3 p, float3 n, float3 dir, float rough) {
    float3 start = offsetSurface(p, n, dir);
    float4 origin = mul(cam.view_proj, float4(start, 1));
    if (origin.w < 0.12 || origin.w > 95) return (SpecularHit)0;
    SpecularHit hit = evalSsrHit(cam, pixel, start, origin, dir, rough);
    hit.confidence *= 1.0 - smoothstep(60.0, 95.0, origin.w);
    return hit;
}

#include "effects/restir_reflections.slang"

uint2 reflection<let reuse:bool>(GpuCamera cam,uint2 pixel,uint index) {
    ReflSurface s;
    if(!loadReflSurface(cam,pixel,s)) return 0;
    bool glossy=reuse && s.width>0.20;
    GlossySample proposal=(GlossySample)0;
    if(glossy)proposal=resampleGlossy(cam,pixel,index,s.p,s.n,s.dir,s.width);
    SpecularHit hit=incoming(cam,pixel,s.p,s.n,glossy?proposal.direction:s.dir,s.width);
    if(glossy) {
        // Record misses too. Selecting only successful paths would bias
        // the next proposal and suppress newly uncovered directions.
        proposal.path.distance=hit.confidence<0.002?0:hit.distance;
        ((SpecularPath*)pc.current)[index]=proposal.path;
        hit.light*=proposal.weight;
    }
    return packReflResult(pixel,index,s,hit);
}

void traceReflection<let reuse:bool>(uint3 id) {
    uint w=reflWidth(), h=reflHeight();
    if (id.x>=w || id.y>=h) return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint i=id.y*w+id.x;
    ((uint2*)pc.signal)[i]=reflection<reuse>(cam,id.xy,i);
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_classify(uint3 id:SV_DispatchThreadID) {
    uint w=reflWidth(), h=reflHeight();
    if (id.x>=w || id.y>=h) return;
    uint i=id.y*w+id.x;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    ReflSurface s;
    bool active = false;
    if (loadReflSurface(cam, id.xy, s)) {
        active = true;
        if ((pc.temporal & 1u) == 0u || s.width <= 0.20) {
            float3 start = offsetSurface(s.p, s.n, s.dir);
            float originW = mul(cam.view_proj, float4(start, 1.0)).w;
            if (originW < 0.12 || originW > 95.0) active = false;
        }
    }
    if (!active) {
        ((uint2*)pc.signal)[i]=0;
        return;
    }
    ((uint*)(pc.work+16))[appendJob64((uint*)pc.work)]=i;
}

// Distinct entry points let the compiler remove proposal logic entirely
// when the optional resampler is disabled.
[shader("compute")]
[numthreads(8,8,1)]
void cs_main(uint3 id:SV_DispatchThreadID) { traceReflection<false>(id); }
[shader("compute")]
[numthreads(8,8,1)]
void cs_resampled(uint3 id:SV_DispatchThreadID) { traceReflection<true>(id); }

[shader("compute")]
[numthreads(8,8,1)]
void cs_composite(uint3 id:SV_DispatchThreadID) {
    uint w=reflWidth(), h=reflHeight();
    if (id.x>=w || id.y>=h) return;
    uint i=id.y*w+id.x;
    uint2 data=((uint2*)pc.signal)[i*(1u+(pc.temporal&1u))];
    // Non-reflective pixels with no disappeared-reflection tag already carry `spec_occ <= 1.0`,
    // which `AtmosphereComposite` (`max(1.0, surface.a)`) and `Transmission` clamp identically.
    if (data.y == 0u) return;
    uint outSlot=reflOutput();
    float4 base=gStorageImages[outSlot][id.xy];
    uint confBits=(data.y>>16)&255u;
    if(confBits!=0u){
        float confidence=float(confBits)*(1.0/255.0);
        float3 sky=unpackRadiance(((uint*)pc.environment)[i]);
        base.rgb=max(0.0,base.rgb+confidence*(unpackRadiance(data.x)-sky));
    }
    // Only the composite has finished consuming specular occlusion.
    // Carry reflection instability to the final AA resolve in the same lane.
    base.a=1.0+float((data.y>>13)&7u)/7.0;
    gStorageImages[outSlot][id.xy]=base;
}
