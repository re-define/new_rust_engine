// Screen probe gather reads the current resolved world lighting.
import common;
#include "air_segment.slang"
#include "bsdf.slang"
#include "light_sampling.slang"
#include "surface_trace.slang"
#include "world_cache.slang"
#include "radiance_cache.slang"
#ifdef USE_RAY_QUERY
#include "ray_query.slang"
#include "ray_coverage.slang"
#include "material_eval.slang"
#include "ray_surface.slang"
#endif

struct GiPush {
    uint64_t camera, vis, tlas, probes, scratch, cache, work, rayLights, directional, prev_pixels, pixels, bindings;
    uint direct, indirect, normal, albedo, reserved, history, motion, step_size;
};
[[vk::push_constant]] ConstantBuffer<GiPush> pc;

#include "probe_support.slang"
#include "gi_surface.slang"

#include "gi_placement.slang"

uint traceMode(GpuCamera cam) {
    return (pc.tlas!=0?1u:0u) ^ (pc.cache!=0?2u:0u) ^ (pc.directional!=0?4u:0u) ^ mixBits(cam.surfaceEpoch);
}
#include "history.slang"
bool historyValid(GpuCamera cam) {
    return pc.history==2 && validPixels(cam,pc.prev_pixels,traceMode(cam));
}

// Stratify the projected disk by area and rotate it per probe and frame.
float3 primaryDirection(float3 n,float2 rotation,uint i,uint count) {
    float3 t = normalize(cross(n, abs(n.y) < 0.99 ? float3(0,1,0) : float3(1,0,0)));
    float phi = 6.2831853 * frac(rotation.x + i * 0.61803399);
    float r2 = (i + rotation.y) / float(count);
    return sqrt(r2)*(t*cos(phi) + cross(n,t)*sin(phi)) + sqrt(saturate(1-r2))*n;
}

// The primary sky term is integrated in the ambient pass. All sources
// here contain bounce lighting only, in scene-linear units.
float3 gatherRay(GpuCamera cam,Surface from,float3 direction,uint seed,bool hasFar,out uint source) {
    source=FB_GI_ENVIRONMENT;
    float3 value=0,weight=1;
    [loop] for(uint hop=0;hop<2;hop++) {
        Surface target;
        float3 direct;
        bool screen;
        float3 origin=offsetSurface(from.p,from.ng,direction);
        screen=screenRay(cam,origin,direction,RC_EXTENT,target,direct);
        if(!screen) {
#ifdef USE_RAY_QUERY
            RcRegion region;
            bool farField=hasFar && hop==0 && rcRegion(cam,from.p,region);
            float limit=farField?max(6.0,2*rcMinimum(region.level)):RC_EXTENT;
            RayHit hit;
            bool found=closestSurface(cam,pc.bindings,pc.tlas,origin,direction,limit,hit);
            if(!found && farField) {
                FarLighting far;
                if(rcInterpolate(cam,pc.directional,region,from.p,direction,limit,RC_EXTENT,false,far)) {
                    source=FB_GI_RADIANCE;
                    if(far.hitWeight>0) {
                        float4 air=secondaryAir(cam,from.p,from.p+direction*far.distance);
                        value+=air.rgb*far.hitWeight+far.radiance*air.a;
                    }
                    break;
                }
                // An edited or occluded corner cannot truncate the ray.
                found=closestSurfaceFrom(cam,pc.bindings,pc.tlas,origin,direction,limit,RC_EXTENT,hit);
            }
            if(!found || !decodeHit(cam,hit,origin,direction,target,screen,direct))break;
#else
            break;
#endif
        }
        float4 air=secondaryAir(cam,from.p,target.p);
        // Screen color already contains direct lighting. Only ask for the
        // missing indirect component on a screen hit.
        RadianceRecord l;
        bool cached=pc.cache!=0 && !target.moving && any(target.diffuse>0) &&
            readCache(cam,pc.cache,describe(cam,target),l);
        if(hop==0)source=screen?FB_GI_SCREEN:(cached?FB_GI_SURFACE:FB_GI_SHADED);
        if(cached) {
            float3 outgoing=screen ? direct+target.diffuse*unpackRadiance(l.incoming)
                                   : unpackRadiance(l.outgoing);
            value+=weight*throughAir(air,outgoing);
            countCache(viewFeedback(cam),FB_GI_REUSE);
            break;
        }
#ifdef USE_RAY_QUERY
        if(!screen)direct=diffuseHitLighting(cam,pc.tlas,pc.bindings,
            target.p,target.ng,target.n,target.diffuse,target.emission);
#endif
        value+=weight*throughAir(air,limitRadiance(direct));
        if(!any(target.diffuse>0))break;
        weight*=target.diffuse*air.w;
        from=target;
        direction=cosineDirection(target.n,seed^0x5763b91du);
    }
    return limitRadiance(value);
}

uint probeSeed(GpuCamera cam,uint index) {
    return mixBits(index>>1)^cam.screen_and_counts.w^((index&1)*0x5c409a1du);
}

uint planRays(GpuCamera cam,Probe p,uint index,out float trust,out RadianceRecord prior) {
    prior=(RadianceRecord)0;
    trust=0;
    uint2 pixel=seedPixel(p,cam.screen_and_counts.x);
    float4 motion=gTextures[pc.motion].Load(int3(pixel,0));
    bool extra=(index&1)!=0;
    bool split=((Probe*)pc.probes)[index^1u].normal.w>0;
    bool eligible=pc.cache!=0 && motion.z>0 && historyValid(cam);
    bool distant=eligible && dot(p.position.xyz,p.position.xyz)>36*36;
    uint count=split?(extra?2u:3u):(distant?2u:4u);
    if(eligible && !movingReceiver(cam,p.position.xyz,pixel,motion)) {
        SurfaceRecord key=makeSurface(cam,p.position.xyz,p.normal.xyz,asuint(p.radiance.w),
                                     unpackRadiance(asuint(p.radiance.z)),0);
        if(readCache(cam,pc.cache,key,prior) && prior.samples>=3u && cam.screen_and_counts.w-prior.frame<=3u) {
            float y=lightLuma(unpackRadiance(prior.incoming));
            float variance=max(0.0,asfloat(prior.moment)-y*y);
            float uncertainty=variance/(float(prior.samples)*(0.015+y*y));
            trust=0.65*saturate(float(prior.samples)/8)*(1-smoothstep(0.5,2.0,uncertainty));
            if(trust>0.38 && (mixBits(probeSeed(cam,index)^0xb42e6d5du)&3u)!=0) {
                uint saved=count/2;
                count-=saved;
                sumCache(viewFeedback(cam),FB_GI_SAVED_RAYS,saved);
            }
        }
    }
    return count;
}

// One atomic reservation per wave. The first three words of work are a
// VkDispatchIndirectCommand, the fourth is the exact number of live rays.
[shader("compute")]
[numthreads(64,1,1)]
void cs_schedule(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=(cam.screen_and_counts.xy+7)/8;
    uint index=probeThread(id);
    if(index>=grid.x*grid.y*2)return;
    Probe* probes=(Probe*)pc.probes;
    Probe p=probes[index];
    if(p.normal.w<=0)return;
    RadianceRecord prior;
    float trust;
    uint count=planRays(cam,p,index,trust,prior);
    uint total=WaveActiveSum(count);
    uint rank=WavePrefixSum(count);
    uint* queue=(uint*)pc.work;
    uint base=0;
    if(WaveIsFirstLane()) {
        InterlockedAdd(queue[3],total,base);
        uint groups=(base+total+63u)/64u;
        InterlockedMax(queue[0],min(groups,PROBE_ROW_GROUPS));
        if(groups>PROBE_ROW_GROUPS)
            InterlockedMax(queue[1],(groups+PROBE_ROW_GROUPS-1)/PROBE_ROW_GROUPS);
    }
    uint offset=WaveReadLaneFirst(base)+rank;
    [loop]for(uint j=0;j<count;j++)queue[4+offset+j]=rayJob(index,count,j);
    RcRegion region;
    bool covered=rcCovered(cam,pc.directional,p.position.xyz,region);
    probes[index].radiance=float4(asfloat((offset<<3)|count|(covered?0x80000000u:0u)),trust,asfloat(prior.incoming),asfloat(prior.moment));
    uint64_t feedback=viewFeedback(cam);
    sumCache(feedback,FB_GI_PRIMARY,1u-(index&1u));
    sumCache(feedback,FB_GI_EDGE,index&1u);
    sumCache(feedback,FB_GI_RAYS,count);
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_trace(uint3 id:SV_DispatchThreadID) {
    uint index=probeThread(id);
    uint* queue=(uint*)pc.work;
    if(index>=queue[3])return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint3 job=decodeJob(queue[4+index]);
    Probe p=((Probe*)pc.probes)[job.x];
    Surface s=(Surface)0;
    s.p=p.position.xyz;
    s.n=p.normal.xyz;
    s.ng=s.n;
    uint seed=probeSeed(cam,job.x);
    // R2 progression with a spatial Cranley-Patterson rotation. The fixed
    // point increment avoids losing phase as the global frame counter grows.
    uint2 shift=uint2(mixBits(job.x),mixBits(job.x^0x2858a12du));
    uint2 r2=shift+cam.screen_and_counts.w*uint2(3242174889u,2447445414u);
    float2 rotation=float2(r2>>8)*(1.0/16777216.0);
    float3 dir=primaryDirection(s.n,rotation,job.z,job.y);
    uint source;
    float3 value=gatherRay(cam,s,dir,seed+job.z*0x9e3779b9u,(asuint(p.radiance.x)>>31)!=0,source);
    ((uint*)pc.rayLights)[index]=packRadiance(value);
    uint64_t fb=viewFeedback(cam);
    sumCache(fb,FB_GI_RADIANCE,source==FB_GI_RADIANCE?1u:0u);
    sumCache(fb,FB_GI_SCREEN,source==FB_GI_SCREEN?1u:0u);
    sumCache(fb,FB_GI_SURFACE,source==FB_GI_SURFACE?1u:0u);
    sumCache(fb,FB_GI_SHADED,source==FB_GI_SHADED?1u:0u);
    sumCache(fb,FB_GI_ENVIRONMENT,source==FB_GI_ENVIRONMENT?1u:0u);
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_integrate(uint3 id:SV_DispatchThreadID) {
    uint index=probeThread(id);
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=(cam.screen_and_counts.xy+7)/8;
    if(index>=grid.x*grid.y*2)return;
    Probe* probes=(Probe*)pc.probes;
    Probe p=probes[index];
    if(p.normal.w<=0)return;
    uint range=asuint(p.radiance.x)&0x7fffffffu;
    uint count=range&7u;
    float4 sum=0;
    [loop]for(uint i=0;i<count;i++) {
        float3 v=unpackRadiance(((uint*)pc.rayLights)[(range>>3)+i]);
        float y=lightLuma(v);
        sum+=float4(v,y*y);
    }
    float4 history=float4(unpackRadiance(asuint(p.radiance.z)),p.radiance.w);
    probes[index].radiance=lerp(sum/float(count),history,p.radiance.y);
}

float varianceGI(float4 signal) {
    float l = lightLuma(signal.rgb);
    return max(0,signal.w-l*l);
}

// Two non-in-place à-trous steps. Carry E[L²] through the same weights as
// irradiance so that high sampling variance does not lock in noisy edges.
[shader("compute")]
[numthreads(8,8,1)]
void cs_filter(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint2 grid = (cam.screen_and_counts.xy+7)/8;
    if (any(id.xy >= grid)) return;
    uint index = (id.x + id.y*grid.x)*2+id.z;
    Probe c = ((Probe*)pc.probes)[index];
    if (c.position.w != 0) {
        float width = probeWidth(cam,c.normal.w)*pc.step_size;
        float4 sum = c.radiance;
        float total = 1;
        [unroll] for (int i=0; i<9; ++i) {
            if (i == 4) continue;
            int2 delta = int2(i%3,i/3)-1;
            int2 xy = int2(id.xy) + delta*int(pc.step_size);
            if (any(xy<0) || any(xy>=int2(grid))) continue;
            uint tap=(xy.x+xy.y*grid.x)*2;
            Probe p=((Probe*)pc.probes)[tap];
            Probe other=((Probe*)pc.probes)[tap+1];
            float w=seedSupport(c,p,width);
            float alternate=seedSupport(c,other,width);
            if(alternate>w){ p=other; w=alternate; }
            w *= (delta.x == 0 || delta.y == 0) ? 0.5 : 0.25;
            if (pc.step_size > 1) {
                float sigma = sqrt(varianceGI(c.radiance)+varianceGI(p.radiance));
                float diff = abs(lightLuma(p.radiance.rgb-c.radiance.rgb));
                w *= exp2(-diff/(0.04+2*sigma));
            }
            sum += p.radiance*w;
            total += w;
        }
        c.radiance = sum/total;
    }
    ((Probe*)pc.scratch)[index] = c;
}

// 16 bytes per pixel. RG/B and E[L²], linear Z, 11-bit surface signature,
// 5-bit age (zero is invalid), 9+9-bit oct normal, 14-bit lighting revision.
uint4 encodePixel(float4 value, float depth, float tag, uint age, float3 n,uint lights) {
    if (depth > 65504 || tag == 0 || any(!isfinite(value))) return 0;
    uint flags = packGuide(depth,tag,age);
    return uint4(packPair(value.xy),packPair(value.zw),flags,historyNormal(n,lights));
}

float4 accumulate(GpuCamera cam, uint2 px, float3 n, float4 motion, float4 current,uint lights,
                  bool covered, out uint age) {
    age = covered ? 1 : 0;
    if (motion.z <= 0 || !historyValid(cam)) return current;
    uint2 extent = cam.screen_and_counts.xy;
    HistoryPlane plane=previousPlane(cam,motion,float2(px),n,lights);
    int2 base=int2(floor(plane.pixel));
    float2 f=frac(plane.pixel);
    float4 sum = 0;
    float weight = 0, frames = 0;
    [unroll] for (int i=0; i<4; ++i) {
        int2 offset = int2(i&1,i>>1);
        int2 tap = base+offset;
        if (any(tap<0) || any(tap>=int2(extent))) continue;
        uint4 data = ((uint4*)pc.prev_pixels)[tap.x+tap.y*extent.x];
        uint count=data.z>>27;
        float2 tent=1-abs(f-float2(offset));
        float w=tent.x*tent.y*compatible(plane,data.zw,tap);
        if(w<=0)continue;
        sum += float4(unpackPair(data.x),unpackPair(data.y))*w;
        frames += count*w;
        weight += w;
    }
    if (weight < 0.05) return current;
    float4 old = sum/weight;
    if (!covered) {
        // A silhouette may miss every probe. Bridge a short gap without
        // ever borrowing a sample from a different object.
        age = uint(frames/weight)*3/4;
        return age > 0 ? old : current;
    }
    // Moments describe luminance. A single saturated red or blue sample
    // should not reject an entire stable history via an RGB peak test.
    float sigma=sqrt(varianceGI(current)+0.40*varianceGI(old));
    float radius=0.035+1.5*sigma;
    float delta=lightLuma(abs(old.rgb-current.rgb));
    float trust=saturate(radius/max(delta,0.0001));
    old=lerp(current,old,trust);
    float limit = lerp(24.0,8.0,saturate(length(motion.xy*extent)/24.0));
    age = uint(min(limit,1 + round(frames/weight * saturate(weight*2) * trust)));
    return lerp(old,current,1.0/age);
}

// A workgroup covers one probe tile. Fetch its 3x3 support once for all 64 pixels.
groupshared Probe neighborhood[18];
groupshared float2 samplePixel[18];

[shader("compute")]
[numthreads(8,8,1)]
void cs_resolve(uint3 id:SV_DispatchThreadID, uint lane:SV_GroupIndex) {
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint2 extent = cam.screen_and_counts.xy;
    uint2 grid = (extent+7)/8;
    if(all(id.xy==0) && pc.history!=0) {
        stampPixels(cam,pc.pixels,traceMode(cam));
    }
    if (lane < 18) {
        int2 xy = int2(id.xy/8) + int2((lane/2)%3,lane/6)-1;
        Probe p = (Probe)0;
        if (all(xy>=0) && all(xy<int2(grid)))
            p = ((Probe*)pc.probes)[(xy.x+xy.y*grid.x)*2+(lane&1)];
        uint2 pixel=0;
        if(p.normal.w>0 && !projectPixel(cam,p.position.xyz,pixel))p=(Probe)0;
        neighborhood[lane]=p;
        samplePixel[lane]=float2(pixel);
    }
    GroupMemoryBarrierWithGroupSync();
    if (any(id.xy >= extent)) return;
    uint idx = id.x + id.y*extent.x;
    Surface s;
    if (!loadSurface(cam,id.xy,s) || !any(s.diffuse > 0)) {
        if (pc.history != 0) ((uint4*)pc.pixels)[idx] = 0;
        return;
    }
    float4 motion = gTextures[pc.motion].Load(int3(id.xy,0));
    float depth = abs(mul(cam.view,float4(s.p,1)).z);
    float width = probeWidth(cam,depth);
    float4 sum = 0;
    float total = 0;
    [loop] for (int i=0; i<18; ++i) {
        Probe p = neighborhood[i];
        if(p.normal.w<=0 || p.position.w!=motion.w) continue;
        float2 delta = (samplePixel[i]-float2(id.xy))/8.0;
        float w = surfaceWeight(s.p,s.n,motion.w,width,p) * exp2(-1.6*dot(delta,delta));
        sum += p.radiance*w;
        total += w;
    }
    bool covered=total>0.005;
    if(!covered) {
        sum=0; total=0;
        [loop]for(int j=0;j<18;j++) {
            Probe p=neighborhood[j];
            float w=coplanarSupport(s.p,s.n,width,p);
            if(w<=0)continue;
            float2 delta=(samplePixel[j]-float2(id.xy))/8.0;
            w*=exp2(-1.6*dot(delta,delta));
            sum+=w*p.radiance;
            total+=w;
        }
        covered=total>0.06;
    }
    sumCache(viewFeedback(cam),FB_GI_GAPS,covered?0u:1u);
    countCache(viewFeedback(cam),FB_GI_PIXELS);
    float4 value = covered ? sum/max(total,0.005) : float4(0);
    if (pc.history != 0) {
        uint age;
        uint lights=historyLighting(cam,s.p);
        value = accumulate(cam,id.xy,s.n,motion,value,lights,covered,age);
        ((uint4*)pc.pixels)[idx] = encodePixel(value,depth,motion.w,age,s.n,lights);
    }
    float4 indirect = gStorageImages[pc.indirect][id.xy];
    indirect.rgb += s.diffuseScale * value.rgb;
    gStorageImages[pc.indirect][id.xy] = indirect;
}
