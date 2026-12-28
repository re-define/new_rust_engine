// The sampled source is the lit frame before reflections. Keep
// misses distinct from black hits so a dark occluder can replace bright sky.
import core.common;
#include "core/weather.slang"
#include "core/bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "sampling/distribution.slang"
#include "raytracing/surface_trace.slang"
#include "effects/reflections_common.slang"

SpecularHit incoming(GpuCamera cam,float3 p,float3 n,float3 dir,float rough,float energy) {
    SpecularHit hit=(SpecularHit)0;
    float3 start=offsetSurface(p,n,dir);
    float4 origin=mul(cam.view_proj,float4(start,1));
    if(origin.w<0.12 || origin.w>95) return hit;
    float cone=0;
    uint w=reflWidth(), h=reflHeight();
    float3 ssr=traceSsr(origin,mul(cam.view_proj,float4(dir,0)),rough,float2(w,h),cone);
    float extent=reflExtent(rough);
    if(ssr.z>0) {
        float3 q;
        uint2 px=min(uint2(ssr.xy*cam.screen_and_counts.xy),cam.screen_and_counts.xy-1);
        if(reconstructWorldPosFromVis64(cam,pc.visibility,px,cam.screen_and_counts.xy,q)) {
            float t=dot(q-start,dir);
            float error=length(q-start-t*dir);
            float limit=0.035+length(q)*2.5/float(h);
            if(t>0.02 && error<limit) {
                hit.light=reflScreenLight(ssr.xy,cone);
                hit.confidence=ssr.z*(1-smoothstep(0.3*limit,limit,error))*(1-smoothstep(0.6*extent,extent,t));
                hit.distance=t;
                hit.source=1;
            }
        }
    }
    hit.confidence*=1.0-smoothstep(60.0,95.0,origin.w);
    return hit;
}

#include "effects/restir_reflections.slang"

uint2 reflection<let reuse:bool>(GpuCamera cam,uint2 pixel,uint index) {
    ReflSurface s;
    if(!loadReflSurface(cam,pixel,s)) return 0;
    bool glossy=reuse && s.width>0.20;
    GlossySample proposal=(GlossySample)0;
    if(glossy)proposal=resampleGlossy(cam,pixel,index,s.p,s.n,s.dir,s.width);
    SpecularHit hit=incoming(cam,s.p,s.n,glossy?proposal.direction:s.dir,s.width,s.energy);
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
    if (!loadReflSurface(cam,id.xy,s)) {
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
    uint2 data=((uint2*)pc.signal)[i*(1u+pc.temporal)];
    uint outSlot=reflOutput();
    float4 base=gStorageImages[outSlot][id.xy];
    if(data.y!=0){
        float confidence=float((data.y>>16)&255u)*(1.0/255.0);
        float3 sky=unpackRadiance(((uint*)pc.environment)[i]);
        base.rgb=max(0.0,base.rgb+confidence*(unpackRadiance(data.x)-sky));
    }
    // Only the composite has finished consuming specular occlusion.
    // Carry reflection instability to the final AA resolve in the same lane.
    base.a=1.0+float((data.y>>13)&7u)/7.0;
    gStorageImages[outSlot][id.xy]=base;
}
