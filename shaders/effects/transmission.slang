// Scene-linear light before camera-path atmosphere. The first interface already
// has its specular and residual diffuse terms in pc.lighting.
import core.common;
#include "core/bsdf.slang"
#include "core/dielectric.slang"
#include "raytracing/surface_trace.slang"
#include "sampling/dispatch_queue.slang"
#ifdef USE_RAY_QUERY
#include "core/weather.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "raytracing/ray_query.slang"
#include "raytracing/ray_coverage.slang"
#include "material/material_eval.slang"
#include "raytracing/ray_surface.slang"
#include "raytracing/hit_lighting.slang"
#include "raytracing/secondary_radiance.slang"
#endif

struct TransmissionPush {
    uint64_t camera,visibility,tlas,bindings,skySh,queue;
    uint lighting,normal,albedo,sky,brdf,output,width,height;
};
[[vk::push_constant]] ConstantBuffer<TransmissionPush> pc;

bool clearMedium(GpuMaterial m) {
    return m.medium.x>0 && m.medium.z==0 && uint(m.pbr_params.w)==SHADING_PBR;
}

float4 loadLighting(uint2 px) {
    return pc.lighting == 0xFFFFFFFFu
        ? gStorageImages[pc.output][px]
        : gTextures[pc.lighting].Load(int3(px, 0));
}

float3 background(GpuCamera cam,float3 p,float3 dir,float rough) {
    // Single-layer visibility cannot recover a hidden surface. A displaced
    // lookup is usable only for an opaque, deeper point close to the ray.
    float t=0.04;
    [loop] for (uint i=0;i<10;i++,t*=2.3) {
        uint2 px;
        float3 q;
        if(!projectPixel(cam,p+dir*t,px)) break;
        if(!reconstructWorldPosFromVis64(cam,pc.visibility,px,cam.screen_and_counts.xy,q)) continue;
        float along=dot(q-p,dir);
        if(along<=0.01 || dot(q,q)<=dot(p,p)) continue;
        float tolerance=max(0.002,length(q)*1.25/pc.height);
        if(length(q-p-dir*along)>tolerance) continue;
        if(clearMedium(surfaceMaterial(cam,surfaceKey(cam,px)))) continue;
        float3 n;
        float r,a;
        bool brick;
        if(!unpackGbufNormal(gTextures[pc.normal].Load(int3(px,0)),n,r,brick,a) || dot(n,dir)>=0) continue;
        return loadLighting(px).rgb;
    }
    return sampleSkyPrefilter(pc.sky,dir,rough);
}

struct Boundary {
    float3 p,n;
    uint material;
    float metal;
    uint instance;
    bool front;
};

#ifdef USE_RAY_QUERY
static const float INTERFACE_EPS=0.00035;
static const float SEARCH_RANGE=96.0;

// Recover the actual ray instance at the entry. Raster IDs, draw indices,
// material slots and acceleration structure instance indices are independent.
bool findEntry(GpuCamera cam,float3 dir,inout Boundary entry) {
    float band=clamp(length(entry.p)*0.0015,0.006,0.10);
    float3 origin=entry.p-dir*band;
    RayHit h;
    if(!closestSurfaceFrom(cam,pc.bindings,pc.tlas,origin,dir,0,band*2,pixelCone(cam),h)
       || !matchesRayMaterial(pc.bindings,h,entry.material)) return false;
    entry.p=origin+dir*h.t;
    entry.instance=h.instance;
    entry.front=h.front;
    return true;
}

// Read the interpolated geometric interface without fetching textures or
// evaluating an entire surface graph just to find a dielectric exit.
bool boundaryNormal(GpuCamera cam,RayHit hit,float3 dir,out float3 n) {
    n=0;
    RayBinding row;
    float3 pos[3];
    float2 vuv[3];
    uint normalOct[3];
    bool hasDef;
    float3 def[3];
    if(!fetchRayTriangle(cam,pc.bindings,hit.instance,hit.cluster,hit.primitive,row,pos,vuv,normalOct,hasDef,def)) return false;
    [unroll] for(uint i=0;i<3;i++) {
        n+=unpackVertexNormal(normalOct[i])*hit.weights[i];
    }
    n=unitOr(mul(hit.normalToWorld,n),-dir);
    if(dot(n,dir)>0) n=-n;
    return true;
}

bool findExit(GpuCamera cam,Boundary entry,float3 p,float3 dir,out RayHit exitHit) {
    return closestSurfaceFrom(cam,pc.bindings,pc.tlas,p,dir,INTERFACE_EPS,SEARCH_RANGE,pixelCone(cam),exitHit)
        && exitHit.instance==entry.instance && exitHit.front!=entry.front;
}
#endif

// Use authored thickness for a thin sheet. Closed solids measure every
// interior segment, including up to two total internal reflections.
bool traverseMedium(GpuCamera cam,Boundary entry,GpuMaterial m,inout float3 dir,
                    out float3 start,inout float3 weight) {
    float3 n=dot(entry.n,dir)>0 ? -entry.n : entry.n;
    float ior=m.coat.w;
    Interface inner=dielectric(dir,n,rcp(ior));
    float coat=1-m.coat.x*schlick(saturate(-dot(n,dir)),0.04);
    weight*=inner.transmit*coat*m.medium.x*(1-entry.metal);
    start=entry.p;
    if(!any(weight>1e-5)) return false;
    bool exited=false;
#ifdef USE_RAY_QUERY
    RayHit back;
    if(entry.instance!=0xffffffffu && m.medium.w==0) {
        float3 ray=inner.direction;
        [loop] for(uint bounce=0;bounce<3;++bounce) {
            float3 normal;
            if(!findExit(cam,entry,start,ray,back) || !boundaryNormal(cam,back,ray,normal)) {
                if(bounce>0) return false;
                break;
            }
            weight*=beerLambert(m.absorption,back.t);
            start+=ray*back.t;
            Interface outer=dielectric(ray,normal,ior);
            if(!outer.internal) {
                dir=outer.direction;
                weight*=outer.transmit;
                return true;
            }
            if(bounce==2) return false;
            ray=outer.direction;
        }
    } else if(entry.instance!=0xffffffffu && findExit(cam,entry,start,dir,back)) {
        // The mesh may be a much thicker proxy for the same thin sheet.
        start+=dir*back.t;
        exited=true;
    }
#endif
    float3 through=slabOffset(inner.direction,n,m.medium.y);
    weight*=beerLambert(m.absorption,length(through))*inner.transmit;
    if(exited) {
        float3 lateral=through-dir*(dot(n,through)/min(-0.001,dot(n,dir)));
        start+=lateral;
    } else {
        // Single-sided thin sheet or missed back-face: advance strictly past the entry plane
        // so the continuation ray cannot self-intersect the same glass triangle.
        start+=through+dir*0.0015;
    }
    return true;
}

float3 transmitted(GpuCamera cam,Boundary entry,float3 dir,float rough) {
    float3 weight=1;
    float3 light=0;
#ifdef USE_RAY_QUERY
    if(length(entry.p)<SEARCH_RANGE && findEntry(cam,dir,entry)) {
        [loop] for(uint layer=0;layer<3;layer++) {
            GpuMaterial glass=surfaceMaterial(cam,entry.material);
            float3 start;
            if(!traverseMedium(cam,entry,glass,dir,start,weight) || !any(weight>1e-5)) return light;
            RayHit hit;
            if(!closestSurfaceFrom(cam,pc.bindings,pc.tlas,start,dir,INTERFACE_EPS,SEARCH_RANGE,max(1.0/pc.height,0.15*rough*rough),hit))
                return light+weight*sampleSkyPrefilter(pc.sky,dir,rough);
            float3 p=start+hit.t*dir;
            uint2 px;
            float2 uv;
            if(visibleProjection(cam,pc.visibility,pc.normal,p,dir,px,uv)) {
                uint slot=surfaceKey(cam,px)&1023u;
                if(matchesRayMaterial(pc.bindings,hit,slot) && !clearMedium(surfaceMaterial(cam,slot)))
                    return light+weight*loadLighting(px).rgb;
            }
            SurfaceData s;
            if(!hitSurface(cam,pc.bindings,hit,p,dir,s)) return light;
            GpuMaterial next=surfaceMaterial(cam,s.material);
            if(!clearMedium(next))
                return light+weight*outgoingRadiance(cam,pc.tlas,pc.skySh,pc.sky,dir,s,
                    mixBits(asuint(p.x)^asuint(p.y)^asuint(p.z)));
            // Later interfaces contribute their own reflected environment and emission.
            light+=weight*(s.emission+reflectedSky(lobes(next,s.tangent),s.base,s.metal,
                saturate(-dot(dir,s.n)),s.rough,reflect(dir,s.n),pc.sky,pc.brdf));
            entry.p=p;
            entry.n=s.n;
            entry.material=s.material;
            entry.metal=s.metal;
            entry.instance=hit.instance;
            entry.front=hit.front;
            rough=max(rough,s.rough);
        }
        return light+weight*sampleSkyPrefilter(pc.sky,dir,rough);
    }
#endif
    float3 start;
    entry.instance=0xffffffffu;
    if(!traverseMedium(cam,entry,surfaceMaterial(cam,entry.material),dir,start,weight)) return 0;
#ifdef USE_RAY_QUERY
    // Do not fabricate a depth-buffer hit if strict hardware mode could
    // not resolve a ray interface (for example, outside the TLAS range).
    if((cam.camera_flags&CAMERA_FLAG_HARDWARE_TRACE)!=0)
        return weight*sampleSkyPrefilter(pc.sky,dir,rough);
#endif
    return weight*background(cam,start,dir,rough);
}

void shadeTransmissionPixel(GpuCamera cam, uint2 px) {
    float rough,alpha;
    bool brick;
    Boundary entry=(Boundary)0;
    if(unpackGbufNormal(gTextures[pc.normal].Load(int3(px,0)),entry.n,rough,brick,alpha) && !brick) {
        entry.material=surfaceKey(cam,px)&1023u;
        GpuMaterial m=surfaceMaterial(cam,entry.material);
        if(clearMedium(m) && reconstructWorldPosFromVis64(cam,pc.visibility,px,cam.screen_and_counts.xy,entry.p)) {
            float3 color;
            uint shading;
            unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(px,0)),color,shading,entry.metal);
            float3 light=transmitted(cam,entry,normalize(entry.p),rough);
            float4 base=loadLighting(px);
            if(all(isfinite(light))) base.rgb=clamp(base.rgb+light,0.0,65504.0);
            base.a=max(base.a,1.0+m.medium.x*(1-entry.metal));
            gStorageImages[pc.output][px]=base;
            return;
        }
    }
    if(pc.lighting != 0xFFFFFFFFu) {
        gStorageImages[pc.output][px]=loadLighting(px);
    }
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_classify(uint3 id:SV_DispatchThreadID) {
    if(id.x>=pc.width || id.y>=pc.height) return;
    uint2 px=id.xy;
    if(((uint64_t*)pc.visibility)[px.y*pc.width+px.x]==0ull) return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    float3 n;
    float rough,alpha;
    bool brick;
    if(unpackGbufNormal(gTextures[pc.normal].Load(int3(px,0)),n,rough,brick,alpha) && !brick) {
        GpuMaterial m=surfaceMaterial(cam,surfaceKey(cam,px)&1023u);
        if(clearMedium(m)) {
            ((uint*)(pc.queue+16))[appendJob64((uint*)pc.queue)]=px.x|(px.y<<16);
        }
    }
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_compacted(uint3 id:SV_DispatchThreadID) {
    uint idx=linearThread64(id);
    if(idx>=((uint*)pc.queue)[3]) return;
    uint packed=((uint*)(pc.queue+16))[idx];
    GpuCamera cam=*(GpuCamera*)pc.camera;
    shadeTransmissionPixel(cam,uint2(packed&0xffffu,packed>>16));
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_main(uint3 id:SV_DispatchThreadID) {
    if(id.x>=pc.width || id.y>=pc.height) return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    shadeTransmissionPixel(cam,id.xy);
}
