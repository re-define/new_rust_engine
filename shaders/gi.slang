// Sparse adaptive probes. Reconstruct irradiance in screen space and
// publish bounded world-space observations for reuse by other signals.
import common;
#include "air_segment.slang"
#include "bsdf.slang"
#include "light_sampling.slang"
#include "surface_trace.slang"
#include "world_cache.slang"
#ifdef USE_RAY_QUERY
#include "ray_query.slang"
#include "ray_coverage.slang"
#include "material_eval.slang"
#include "ray_surface.slang"
#endif

struct GiPush {
    uint64_t camera, vis, tlas, probes, scratch, cache, claims, candidates, lights, prev_pixels, pixels, bindings;
    uint direct, indirect, normal, albedo, reserved, history, motion, step_size;
};
[[vk::push_constant]] ConstantBuffer<GiPush> pc;

struct Probe {
    float4 position, normal, radiance;
};
struct Surface {
    float3 p, n, ng, diffuse, emission;
    uint revision;
    float diffuseScale;
    bool moving;
};

bool loadSurface(GpuCamera cam, uint2 px, out Surface s) {
    s = (Surface)0;
    if (!reconstructWorldPosFromVis64(cam,pc.vis,px,cam.screen_and_counts.xy,s.p)) return false;
    float rough, alpha, metal;
    bool foliage;
    if (!unpackGbufNormal(gTextures[pc.normal].Load(int3(px,0)),s.n,rough,foliage,alpha)) return false;
    uint shading;
    float3 color;
    unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(px,0)),color,shading,metal);
    s.ng = s.n;
    GpuMaterial m=surfaceMaterial(cam,surfaceKey(cam,px));
    s.revision=m.revision;
    if (shading != SHADING_EMITTER) {
        Lobes l=lobes(m,0);
        s.diffuseScale=(1-metal)*(1-l.transmission)*coatTransmission(l,saturate(dot(s.n,normalize(-s.p))));
        s.diffuse=saturate(color)*s.diffuseScale;
    } else s.emission=color;
    return true;
}

float3 cosineDirection(float3 n, uint seed) {
    float3 disk = sampleDisk(n,seed);
    return disk + n * sqrt(saturate(1-dot(disk,disk)));
}

bool bounce(GpuCamera cam, Surface from, float3 dir, out Surface s, out float3 direct) {
    s = (Surface)0;
    direct = 0;
    float3 origin = offsetSurface(from.p,from.ng,dir);
    float3 p;
#ifdef USE_RAY_QUERY
    RayHit hit;
    if (!closestSurface(cam,pc.bindings,pc.tlas,origin,dir,60.0,hit)) return false;
    p = origin+dir*hit.t;
#else
    if (!traceDepth(cam,pc.vis,origin,dir,4.8,16,p)) return false;
#endif
    uint2 px;
    if (projectPixel(cam,p,px) && loadSurface(cam,px,s)
        && dot(s.n,dir)<0 && length(s.p-p)<max(0.04,length(p)*0.006)) {
        float4 mv=gTextures[pc.motion].Load(int3(px,0));
        s.moving=mv.z<=0 || length(mv.xy*cam.screen_and_counts.xy)>8;
        direct = gTextures[pc.direct].Load(int3(px,0)).rgb;
        return true;
    }
#ifdef USE_RAY_QUERY
    SurfaceData surface;
    if (!hitSurface(cam,pc.bindings,hit,p,dir,0.07,surface)) return false;
    s.p = p;
    s.n = surface.n;
    s.ng = surface.ng;
    s.diffuse = diffuseResponse(surface);
    s.emission=surface.emission;
    s.revision=((GpuMaterial*)cam.cull_materials_bda)[surface.material].revision;
    RayBinding row=((RayBinding*)pc.bindings)[hit.instance+1];
    s.moving=(*(RayGeometry*)row.batch).dynamicNormals!=0;

    direct = secondaryLight(cam,pc.lights,pc.tlas,pc.bindings,surface);
    return true;
#else
    return false;
#endif
}

uint traceMode(GpuCamera cam) {
    return (pc.tlas!=0?1u:0u) ^ (pc.cache!=0?2u:0u) ^ mixBits(cam.surfaceEpoch);
}
#include "history.slang"
bool historyValid(GpuCamera cam) {
    return pc.history==2 && validPixels(cam,pc.prev_pixels,traceMode(cam));
}

float luminanceGI(float3 c) { return dot(c, float3(0.2126,0.7152,0.0722)); }

// Stratify the projected disk by area and rotate it per probe and frame.
float3 primaryDirection(float3 n,float2 rotation,uint i,uint count) {
    float3 t = normalize(cross(n, abs(n.y) < 0.99 ? float3(0,1,0) : float3(1,0,0)));
    float phi = 6.2831853 * frac(rotation.x + i * 0.61803399);
    float r2 = (i + rotation.y) / float(count);
    return sqrt(r2)*(t*cos(phi) + cross(n,t)*sin(phi)) + sqrt(saturate(1-r2))*n;
}

SurfaceRecord describe(GpuCamera cam,Surface s) {
    return makeSurface(cam,s.p,s.n,s.revision,s.diffuse,s.emission);
}

Probe integrate(GpuCamera cam,Surface src,uint2 center,uint sampleIndex,
                uint count,uint seed) {
    float4 motion=gTextures[pc.motion].Load(int3(center,0));
    bool moving=motion.z<=0 || length(motion.xy*cam.screen_and_counts.xy)>8;
    float2 rot=float2(unitSample(seed),unitSample(seed^0x2858a12du));
    float4 sum=0;
    float3 firstBounce=0;
    bool offered=false;
    [loop] for(uint i=0;i<count;++i) {
        uint rng=seed+i*0x9e3779b9u;
        Surface a=(Surface)0;
        float3 first=0, incoming=0;
        float4 firstAir=float4(0,0,0,1);
        float3 dir=primaryDirection(src.n,rot,i,count);
        bool valid=false,reused=false;
        Surface from=src;
        float3 direction=dir;
        // One physical material evaluation site for both bounces. Bound the
        // loop even on surfaces whose second ray hits another diffuse object.
        [loop]for(uint hop=0;hop<2;hop++){
            Surface target;
            float3 radiance;
            if(!bounce(cam,from,direction,target,radiance))break;
            float4 air=secondaryAir(cam,from.p,target.p);
            if(hop!=0){
                incoming=clamp(throughAir(air,radiance),0.0,32.0);
                break;
            }
            valid=true;
            a=target;
            first=radiance;
            firstAir=air;
            firstBounce+=clamp(throughAir(air,first),0.0,32.0);
            if(!any(a.diffuse>0))break;
            RadianceRecord previous;
            if(pc.cache!=0 && (mixBits(rng)&3u)!=0 && readCache(cam,pc.cache,describe(cam,a),previous)) {
                float3 v=unpackRadiance(previous.incoming);
                float lum=luminanceGI(v);
                float variance=max(0.0,asfloat(previous.moment)-lum*lum);
                if(variance<0.04+lum*lum && previous.lifetime>1) {
                    incoming=v;
                    reused=true;
                    countCache(viewFeedback(cam),FB_GI_REUSE);
                    break;
                }
            }
            from=a;
            direction=cosineDirection(a.n,rng^0x5763b91du);
        }
        if(!valid)continue;
        first=clamp(first+a.diffuse*incoming,0.0,32.0);
        if(!reused && !offered && pc.cache!=0) {
            offerCache(cam,pc.claims,pc.candidates,2*sampleIndex+1,describe(cam,a),
                incoming,first,-dir,1,a.moving,rng);
            offered=true;
        }
        // The world entry above stores outgoing radiance at the hit,
        // before attenuation to this particular receiver.
        first=throughAir(firstAir,first);
        float l=luminanceGI(first);
        sum+=float4(first,l*l);
    }
    Probe probe;
    probe.position=float4(src.p,motion.w);
    probe.normal=float4(src.n,abs(mul(cam.view,float4(src.p,1)).z));
    probe.radiance=sum/float(count);
    if(pc.cache!=0) {
        float3 outgoing=gTextures[pc.direct].Load(int3(center,0)).rgb+src.diffuse*probe.radiance.rgb;
        offerCache(cam,pc.claims,pc.candidates,2*sampleIndex,describe(cam,src),
            firstBounce/float(count),outgoing,normalize(-src.p),count,moving,seed^0xa8917d1u);
    }
    return probe;
}

// A sky or metallic center must not erase an entire tile. Test a rotated
// quadrant pattern, then spend a second probe only across a real edge.
[shader("compute")]
[numthreads(8,8,1)]
void cs_trace(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 extent=cam.screen_and_counts.xy;
    uint2 grid=(extent+7)/8;
    if(any(id.xy>=grid))return;
    uint index=id.y*grid.x+id.x;
    uint seed=mixBits(index)^cam.screen_and_counts.w;
    Surface main,edge;
    uint2 center=min(id.xy*8+4,extent-1),other=center;
    bool found=loadSurface(cam,center,main) && any(main.diffuse>0);
    float best=0.0;
    [loop]for(uint j=0;j<4;j++) {
        uint q=(seed+j)&3u;
        uint2 offset=uint2(q&1,q>>1)*4+uint2((seed>>2)&3,(seed>>4)&3);
        uint2 px=min(id.xy*8+offset,extent-1);
        Surface s;
        if(!loadSurface(cam,px,s)||!any(s.diffuse>0)) continue;
        if(!found){main=s;center=px;found=true;continue;}
        float4 a=gTextures[pc.motion].Load(int3(center,0));
        float4 b=gTextures[pc.motion].Load(int3(px,0));
        float discontinuity=abs(dot(main.n,s.p-main.p))/max(0.04,0.012*length(main.p));
        float score=max(1-dot(main.n,s.n),saturate(discontinuity)*0.4);
        score+=a.w!=b.w?1.0:0.0;
        score+=b.z<=0 && a.z>0 ? 0.4:0.0;
        if(score>max(best,0.28)) {edge=s;other=px;best=score;}
    }
    bool extra=found && best>0;
    bool stable=found && pc.cache!=0 && !extra && dot(main.p,main.p)>36*36 &&
                gTextures[pc.motion].Load(int3(center,0)).z>0 && historyValid(cam);
    Probe* result=(Probe*)pc.probes;
    if(!found)result[2*index]=(Probe)0;
    if(!extra)result[2*index+1]=(Probe)0;
    uint probes=found?(extra?2u:1u):0u;
    [loop]for(uint j=0;j<probes;j++){
        if(j==0)countCache(viewFeedback(cam),FB_GI_PRIMARY);
        else countCache(viewFeedback(cam),FB_GI_EDGE);
        uint count=j==1?2u:(extra?3u:(stable?2u:4u));
        result[2*index+j]=integrate(cam,j==0?main:edge,j==0?center:other,
                            2*index+j,count,seed^(j*0x5c409a1du));
    }
}

float probeWidth(GpuCamera cam, float z) {
    return max(0.003,16*z/(abs(cam.proj[1][1])*cam.screen_and_counts.y));
}

// Same-surface support, measured in projected probe spacings. Avoid large
// world coordinates and allow gradual curvature across adjacent samples.
float surfaceWeight(float3 pos, float3 n, float tag, float width, Probe p) {
    if (tag != p.position.w || p.normal.w<=0) return 0;
    float3 d = p.position.xyz - pos;
    float plane = abs(dot(d,n));
    float cosine = saturate(dot(n,p.normal.xyz));
    float attenuation = (2.0*plane + 0.20*length(d)) / width;
    return cosine*cosine*cosine * exp2(-attenuation);
}

float varianceGI(float4 signal) {
    float l = luminanceGI(signal.rgb);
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
            Probe p = ((Probe*)pc.probes)[(xy.x+xy.y*grid.x)*2+id.z];
            float w = surfaceWeight(c.position.xyz,c.normal.xyz,c.position.w,width,p);
            w *= (delta.x == 0 || delta.y == 0) ? 0.5 : 0.25;
            if (pc.step_size > 1) {
                float sigma = sqrt(varianceGI(c.radiance)+varianceGI(p.radiance));
                float diff = abs(luminanceGI(p.radiance.rgb-c.radiance.rgb));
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
    // Clip history in irradiance space, before multiplying by diffuse color.
    float sigma = sqrt(varianceGI(current) + 0.15*varianceGI(old));
    float radius = 0.04 + 1.5*sigma;
    float3 delta = old.rgb-current.rgb;
    float peak = max(abs(delta.r),max(abs(delta.g),abs(delta.b)));
    float trust = saturate(radius / max(peak,0.0001));
    old = lerp(current,old,trust);
    float limit = lerp(24.0,8.0,saturate(length(motion.xy*extent)/24.0));
    age = uint(min(limit,1 + round(frames/weight * saturate(weight*2) * trust)));
    return lerp(old,current,1.0/age);
}

// A workgroup covers one probe tile. Fetch its 3x3 support once for all 64 pixels.
groupshared Probe neighborhood[18];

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
        neighborhood[lane] = p;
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
    float2 loc = (float2(id.xy%8)-4.0)/8.0;
    float4 sum = 0;
    float total = 0;
    [loop] for (int i=0; i<18; ++i) {
        Probe p = neighborhood[i];
        if(p.normal.w<=0 || p.position.w!=motion.w) continue;
        float2 delta = float2((i/2)%3,i/6)-1-loc;
        float w = surfaceWeight(s.p,s.n,motion.w,width,p) * exp2(-1.6*dot(delta,delta));
        sum += p.radiance*w;
        total += w;
    }
    bool covered = total > 0.005;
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
