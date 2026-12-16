// The sampled source is the lit frame before reflections and fog. Keep
// misses distinct from black hits so a dark occluder can replace bright sky.
import common;
#include "air_segment.slang"
#include "bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "surface_trace.slang"
#ifdef USE_RAY_QUERY
#include "ray_query.slang"
#include "ray_coverage.slang"
#include "material_eval.slang"
#include "ray_surface.slang"
#include "hit_lighting.slang"
#endif
#include "secondary_radiance.slang"
#include "world_cache.slang"
#include "radiance_cache.slang"
#include "reflection_filter.slang"

struct ReflectionPush {
    uint64_t camera, visibility, environment, signal;
    uint64_t tlas, bindings, skySh, cache, directional;
    uint lighting,normal,albedo,temporal;
    uint sky,brdf,output,width,height,motion;
    uint64_t previous,current;
};
[[vk::push_constant]] ConstantBuffer<ReflectionPush> pc;

float depthAt(float2 uv) {
    uint2 sz = uint2(pc.width, pc.height);
    uint2 pixel = min(uint2(saturate(uv) * float2(sz)), sz - 1);
    uint64_t v = ((uint64_t*)pc.visibility)[pixel.y * pc.width + pixel.x];
    return asfloat(uint(v >> 32ull));
}

float3 projectToScreen(float4 clip) {
    float3 ndc = clip.xyz / clip.w;
    return float3(ndc.xy * 0.5 + 0.5, ndc.z);
}

// Project once, then linearly interpolate reciprocal depth along the screen segment.
// Reject depth discontinuities instead of reflecting a foreground silhouette onto
// the surface behind it. Only read the G-buffer where the ray remains on screen.
float coneRadius(float pixels,float rough) {
    return clamp(pixels*rough*rough*0.38,0.5,5.5);
}

float3 trace(float4 origin, float4 step, float rough, float2 size, out float cone) {
    cone = 0;
    float lengthLimit = lerp(94.0, 18.0, saturate(rough*rough*4.0));
    if (step.w < 0.0)
        lengthLimit = min(lengthLimit, (origin.w - 0.12) / -step.w);
    if (lengthLimit <= 0.1) return 0;
    float3 p = projectToScreen(origin);
    float3 ray = projectToScreen(origin + step * lengthLimit) - p;
    float2 edge = lerp(p.xy, 1.0 - p.xy, float2(ray.x >= 0.0 ? 1.0 : 0.0, ray.y >= 0.0 ? 1.0 : 0.0));
    float2 limits = edge / max(abs(ray.xy), 1e-6);
    ray *= saturate(min(limits.x, limits.y));
    float pixels = length(ray.xy * size);
    if (pixels < 2) return 0;
    float previous = 0;
    bool inFront = false;
    uint count = clamp(uint(pixels * 0.52), 6u, 36u);
    [loop]
    for (uint i = 1; i <= count; ++i) {
        float f = float(i) / float(count);
        float s = f * (0.22 + 0.78*f);
        float3 samplePos = p + ray * s;
        float surface = depthAt(samplePos.xy);
        if (surface <= samplePos.z) {
            previous = s;
            inFront = true;
            continue;
        }
        if (!inFront) continue;
        float low = previous, high = s;
        [unroll]
        for (uint j = 0; j < 5; ++j) {
            float mid = (low + high) * 0.5;
            float3 at = p + ray * mid;
            if (depthAt(at.xy) <= at.z) low = mid;
            else high = mid;
        }
        float3 hit = p + ray * high;
        float hitDepth = depthAt(hit.xy);
        float relativeError = (hitDepth - hit.z) / max(hitDepth, 1e-7);
        float thickness = 0.032 + 0.07 / max(origin.w, 0.5);
        inFront = false;
        if (relativeError > thickness || high * pixels < 1.8) continue;
        float2 border = min(hit.xy, 1.0-hit.xy);
        float fade = smoothstep(0.002,0.072,min(border.x,border.y));
        float confidence = fade * (1.0-smoothstep(thickness * 0.35, thickness, relativeError));
        cone = coneRadius(high*pixels,rough);
        return float3(hit.xy, confidence);
    }
    return 0;
}

float3 radiance(float2 uv) {
    return gTextures[pc.lighting].SampleLevel(gSamplers[3], uv, 0).rgb;
}

float3 screenLight(float2 uv,float cone) {
    float2 dx = float2(cone / pc.width,0);
    float2 dy = float2(0,cone / pc.height);
    return reflectionCone(radiance(uv), radiance(uv-dx), radiance(uv+dx),
                          radiance(uv-dy), radiance(uv+dy));
}

struct SpecularHit {
    float3 light;
    float distance, confidence;
    uint source;
};

SpecularHit incoming(GpuCamera cam,float3 p,float3 n,float3 dir,float rough,float energy) {
    SpecularHit hit=(SpecularHit)0;
    float3 start=offsetSurface(p,n,dir);
    float4 origin=mul(cam.view_proj,float4(start,1));
    if(origin.w<0.12 || origin.w>95) return hit;
    float cone=0;
    float3 ssr=0;
#ifdef USE_RAY_QUERY
    if((cam.camera_flags&CAMERA_FLAG_HARDWARE_TRACE)==0)
#endif
        ssr=trace(origin,mul(cam.view_proj,float4(dir,0)),rough,float2(pc.width,pc.height),cone);
    float extent=lerp(94.0,18.0,saturate(rough*rough*4.0));
    if(ssr.z>0) {
        float3 q;
        uint2 px=min(uint2(ssr.xy*cam.screen_and_counts.xy),cam.screen_and_counts.xy-1);
        if(reconstructWorldPosFromVis64(cam,pc.visibility,px,cam.screen_and_counts.xy,q)) {
            float t=dot(q-start,dir);
            float error=length(q-start-t*dir);
            float limit=0.035+length(q)*2.5/float(pc.height);
            if(t>0.02 && error<limit) {
                hit.light=throughAir(secondaryAir(cam,p,q),screenLight(ssr.xy,cone));
                hit.confidence=ssr.z*(1-smoothstep(0.3*limit,limit,error))*(1-smoothstep(0.6*extent,extent,t));
                hit.distance=t;
                hit.source=1;
            }
        }
    }
#ifdef USE_RAY_QUERY
    // The BRDF already scales each reflected lobe. Preserve nearby hits
    // even on dark, rough surfaces. Fade only distant contributions to the
    // fallback sky, and shorten the query when the tail has zero weight.
    const float nearRange=2.0; // metres
    float farWeight=(1-smoothstep(0.25,0.36,rough))*smoothstep(0.012,0.045,energy)
                    *(1-smoothstep(52.0,82.0,origin.w));
    if(hit.confidence<0.94) {
        RayHit ray;
        // Only broad lobes can tolerate octahedral directional interpolation.
        // Retain exact hardware hits for mirrors and all nearby blockers.
        RcRegion region;
        bool clip=farWeight>0.0 && rough>=0.265 && pc.directional!=0 && rcCovered(cam,pc.directional,p,region);
        float limit=clip?min(extent,max(10.0,2*rcMinimum(region.level))):extent;
        float rayLimit=farWeight>0.0?limit:nearRange;
        bool found=closestSurface(cam,pc.bindings,pc.tlas,start,dir,rayLimit,ray);
        float fraction=1;
        FarLighting far=(FarLighting)0;
        bool sampled=false;
        if(!found && limit<extent){
            sampled=rcInterpolate(cam,pc.directional,region,p,dir,limit,extent,true,far);
            if(sampled){
                incrementCounter(viewFeedback(cam),FB_RC_REFLECTED);
                fraction=far.hitWeight;
                ray.t=far.distance;
            }else {
                found=closestSurfaceFrom(cam,pc.bindings,pc.tlas,start,dir,limit,extent,ray);
            }
        }
        if(found || (sampled && fraction>0.001)) {
            float3 point=start+ray.t*dir;
            float3 value=far.radiance;
            bool onScreen=false;
            if(found) {
                uint2 px;
                float2 uv;
                onScreen=visibleProjection(cam,pc.visibility,pc.normal,point,dir,px,uv);
                if(onScreen)onScreen=matchesRayMaterial(pc.bindings,ray,surfaceKey(cam,px)&1023u);
                if(onScreen) {
                    // A change of visibility provider must not change the
                    // reconstruction footprint on the same hit.
                    float pixels=length((uv-projectToScreen(origin).xy)*cam.screen_and_counts.xy);
                    value=screenLight(uv,coneRadius(pixels,rough));
                }
            }
            if(found && !onScreen){
                SurfaceData s;
                float spread=max(1.0/pc.height,0.25*rough*rough);
                if(!hitSurface(cam,pc.bindings,ray,point,dir,spread,s)) return hit;
                bool reused=false;
                if(pc.cache!=0 && rough>0.15 && s.rough>0.25 && any(diffuseResponse(s)>0)) {
                    uint rev=((GpuMaterial*)cam.cull_materials_bda)[s.material].revision;
                    SurfaceRecord key=makeSurface(cam,s.p,s.ng,rev,diffuseResponse(s),s.emission);
                    RadianceRecord old;
                    RayBinding binding=((RayBinding*)pc.bindings)[ray.instance+1];
                    if((*(RayGeometry*)binding.batch).dynamicNormals==0 &&
                       readCache(cam,pc.cache,key,old) && old.samples>1) {
                        value=unpackRadiance(old.outgoing)+diffuseResponse(s)*evalSkyLightSH(pc.skySh,s.n);
                        reused=true;
                        incrementCounter(viewFeedback(cam),FB_CACHE_REFLECTED);
                    }
                }
                if(!reused)value=outgoingRadiance(cam,pc.tlas,pc.bindings,pc.skySh,s);
            }
            value=throughAir(secondaryAir(cam,p,point),value);
            float weight=lerp(1.0,farWeight,smoothstep(0.5*nearRange,nearRange,ray.t));
            float w=fraction*(1-hit.confidence)*weight*(1-smoothstep(0.75*extent,extent,ray.t));
            float total=w+hit.confidence;
            if(w>hit.confidence) {
                hit.source=onScreen?2:3;
                hit.distance=ray.t;
            }
            hit.light=lerp(hit.light,value,w/max(total,1e-6));
            hit.confidence=total;
        }
    }
#endif
    hit.confidence*=1.0-smoothstep(60.0,95.0,origin.w);
    return hit;
}

float traceWeight(float r) {
    return 1.0-smoothstep(0.2,0.47,r);
}

#include "restir_reflections.slang"

uint2 reflection<let reuse:bool>(GpuCamera cam,uint2 pixel,uint index) {
    float3 n,p,color;
    float rough,alpha,metal;
    uint shading;
    bool sggx;
    if(!unpackGbufNormal(gTextures[pc.normal].Load(int3(pixel,0)),n,rough,sggx,alpha) || sggx) return 0;
    Lobes l=pixelLobes(cam,pixel);
    float width=l.coat>0?min(rough,l.coatRough):rough;
    if(width>=0.47) return 0;
    unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(pixel,0)),color,shading,metal);
    if(shading!=SHADING_PBR && shading!=SHADING_WATER && shading!=SHADING_TERRAIN) return 0;
    if(!reconstructWorldPosFromVis64(cam,pc.visibility,pixel,cam.screen_and_counts.xy,p)) return 0;
    float3 view=normalize(-p);
    float nv=dot(n,view);
    if(nv<0.015) return 0;
    float3 dir=reflect(-view,n);
    float t=coatTransmission(l,nv);
    float3 base=layerSpecular(l,color,metal,nv,rough,pc.brdf)*(t*t*traceWeight(rough));
    float coat=0;
    if(l.coat>0){
        float2 f=gTextures[pc.brdf].SampleLevel(gSamplers[3],float2(nv,l.coatRough),0).rg;
        coat=(0.04*f.x+f.y)*l.coat*traceWeight(l.coatRough);
    }
    float energy=coat+max(base.r,max(base.g,base.b));
    if(energy<0.001) return 0;
    bool glossy=reuse && width>0.20;
    GlossySample proposal=(GlossySample)0;
    if(glossy)proposal=resampleGlossy(cam,pixel,index,p,n,dir,width);
    SpecularHit hit=incoming(cam,p,n,glossy?proposal.direction:dir,width,energy);
    if(glossy) {
        // Record misses too. Selecting only successful paths would bias
        // the next proposal and suppress newly uncovered directions.
        proposal.path.distance=hit.confidence<0.002?0:hit.distance;
        ((SpecularPath*)pc.current)[index]=proposal.path;
        hit.light*=proposal.weight;
    }
    if(hit.confidence<0.002) return 0;
    float3 old=unpackRadiance(((uint*)pc.environment)[index]);
    float occlusion=gTextures[pc.lighting].Load(int3(pixel,0)).a;
    // Replace each lobe in proportion to its own roughness. Rough substrates
    // under glossy clearcoat retain their broad environment response.
    float3 sky=sampleSkyPrefilter(pc.sky,dir,rough)*base;
    if(coat>0) sky+=sampleSkyPrefilter(pc.sky,dir,l.coatRough)*coat;
    float3 delta=(hit.light*(base+coat)-sky)*occlusion;
    float3 specular=max(old+delta,0);
    // Distance in 1/64 m, confidence, source and perceptual roughness.
    uint metadata=uint(round(hit.distance*64))|(uint(round(saturate(hit.confidence)*255))<<16)|
                  (hit.source<<24)|(uint(round(width*63))<<26);
    return uint2(packRadiance(specular),metadata);
}

void traceReflection<let reuse:bool>(uint3 id) {
    if (id.x>=pc.width || id.y>=pc.height) return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint i=id.y*pc.width+id.x;
    ((uint2*)pc.signal)[i]=reflection<reuse>(cam,id.xy,i);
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
    if (id.x>=pc.width || id.y>=pc.height) return;
    uint i=id.y*pc.width+id.x;
    uint2 data=((uint2*)pc.signal)[i*(1u+pc.temporal)];
    float4 base=gTextures[pc.lighting].Load(int3(id.xy,0));
    if(data.y!=0){
        float confidence=float((data.y>>16)&255u)*(1.0/255.0);
        float3 sky=unpackRadiance(((uint*)pc.environment)[i]);
        base.rgb=max(0.0,base.rgb+confidence*(unpackRadiance(data.x)-sky));
    }
    // Only the composite has finished consuming specular occlusion.
    // Carry reflection instability to the final AA resolve in the same lane.
    base.a=1.0+float((data.y>>13)&7u)/7.0;
    gStorageImages[pc.output][id.xy]=base;
}
