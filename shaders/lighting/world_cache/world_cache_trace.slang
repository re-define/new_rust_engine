import core.common;
#include "core/bsdf.slang"
#include "lighting/world_cache/world_path.slang"
#include "sampling/dispatch_queue.slang"
#include "sampling/microfacet.slang"
#include "raytracing/surface_trace.slang"
#include "lighting/world_cache/world_cache.slang"
#ifdef USE_RAY_QUERY
#define PROBE_FAST_MATERIAL 1
#include "core/weather.slang"
#include "sampling/ray_origin.slang"
#include "raytracing/ray_query.slang"
#include "raytracing/ray_coverage.slang"
#include "material/material_eval.slang"
#include "raytracing/ray_surface.slang"
#include "raytracing/hit_lighting.slang"
#endif

#include "lighting/world_cache/world_cache_write.slang"
#include "lighting/world_cache/world_cache_push.slang"
#include "lighting/gi/gi_surface.slang"

// The owner publishes row+1. A contender only keeps the slot until
// Direct, after a dispatch boundary. Never wait on another wave.
uint allocateWorldRow() {
    uint ticket;
    InterlockedAdd(allocator()[WORLD_HOLES],~0u,ticket);
    if(int(ticket)>0) {
        uint hole=worldFreeList(pc.cache)[ticket-1u];
        if(hole<allocator()[WORLD_FREE_END])return hole;
    }
    uint row;
    InterlockedAdd(allocator()[WORLD_HEAD],1u,row);
    return row;
}
uint reserveWorldSlot(SurfaceRecord s,uint lights) {
    incrementCounter(pc.feedback,FB_CACHE_OFFERS);
    uint key=worldTag(s);
    uint start=worldStart(key);
    uint vacant=0;
    // Non-atomic pre-check avoids 4 global InterlockedOr atomics per vertex on
    // steady-state resident hits (worldKeys never evicts during TraceWorldCache).
    [unroll] for(uint k=0;k<WC_PROBE_STEPS;k++) {
        uint prior=worldKeys(pc.cache)[worldSlot(start,k)];
        if(prior==key)return worldSlot(start,k);
        if(prior==0)vacant|=1u<<k;
    }
    if(vacant!=(1u<<WC_PROBE_STEPS)-1)incrementCounter(pc.feedback,FB_WC_COLLISIONS);
    while(vacant!=0) {
        uint slot=worldSlot(start,uint(firstbitlow(vacant)));
        vacant&=vacant-1u;
        uint prior;
        InterlockedCompareExchange(worldKeys(pc.cache)[slot],0u,key,prior);
        if(prior==key)return slot;
        if(prior!=0)continue;
        uint row=allocateWorldRow();
        uint ref=0;
        if(row<WC_CAPACITY) {
            ref=row+1u;
            RadianceRecord l=(RadianceRecord)0;
            l.lights=lights;
            l.slot=slot;
            l.key=key;
            rowClaims()[row]=WC_UNUSED;
            lightRecords(pc.cache)[row]=l;
            surfaceRecords(pc.cache)[row]=s;
            InterlockedAdd(allocator()[WORLD_LIVE],1u);
            incrementCounter(pc.feedback,FB_WC_NEW);
        } else incrementCounter(pc.feedback,FB_WC_NO_DATA);
        worldRows(pc.cache)[slot]=ref;
        return slot|WC_VERTEX_OWNER;
    }
    incrementCounter(pc.feedback,FB_WC_FULL);
    return WC_SLOT_MASK;
}

WorldVertex observeVertex(GpuCamera cam,Surface s,bool screen,float3 direct,bool terminal) {
    WorldVertex v;
    v.surface=describe(cam,s);
    v.normal=packDirection16(s.n);
    v.lights=structuralIncidentKey(cam,recordPosition(cam,v.surface));
    uint slot=WC_SLOT_MASK;
    if(!s.moving) {
        if(terminal)slot=WC_SLOT_MASK-1u;
        else slot=reserveWorldSlot(v.surface,v.lights);
    }
    v.info=slot|WC_VERTEX_VALID|(screen?WC_VERTEX_SCREEN:0)|(terminal?WC_TERMINAL:0);
    v.outgoingDirect=packRadiance(direct);
    return v;
}

// The primary pixel proposes a ray, not a cache observation. Reflections
// find off-screen surfaces, foliage can seed the opposite hemisphere.
float3 seedDirection(GpuCamera cam,Surface s,uint2 px,float3 sample,out float3 normal) {
    float3 v=normalize(-s.p);
    float nv=saturate(dot(s.n,v));
    Lobes l=pixelLobes(cam,px);
    float coat=l.coat*schlick(nv,0.04);
    float spec=lightLuma(layerSpecular(l,s.base,s.metal,nv,s.roughness,pc.brdf))*(1-coat);
    float glossy=pc.reflections!=0?spec*traceWeight(s.roughness):0;
    float clear=pc.reflections!=0?coat*traceWeight(l.coatRough):0;
    float diffuse=lightLuma(s.diffuse)*saturate(1-spec);
    float back=diffuse*(s.shading==SHADING_FOLIAGE?1.0:saturate(l.subsurface));
    float choice=sample.z*(spec+coat+diffuse+back);
    float2 u=sample.xy;
    normal=s.ng;
    if(choice<glossy+clear) {
        bool top=choice<clear;
        float3 dir=sampleGgxReflection(s.n,v,l.t,top?0:l.aniso,top?l.coatRough:s.roughness,u);
        if(dot(dir,s.n)>0)return dir;
    } else if(choice<glossy+clear+back)normal=-normal;
    return cosineConcentric(normal,u);
}

float3 worldRayOrigin(float3 p,float3 n,float3 dir,bool primary) {
    float bias=primary?0.005:0.001;
    return p+dir*bias+n*((1-saturate(dot(n,dir)))*0.5*bias);
}
bool queryWorldSurface(GpuCamera cam,float3 origin,float3 dir,
                       out Surface s,out bool screen,out float3 light) {
    s=(Surface)0;
    light=0;
    const float extent=float(GI_TRACE_METRES);
    screen=false;
#ifdef USE_RAY_QUERY
    incrementCounter(viewFeedback(cam),FB_WC_HW_RAYS);
    RayHit hit;
    if(!closestSurfaceFrom(cam,pc.bindings,pc.tlas,origin,dir,0.0,extent,PROBE_CONE,hit)) {
        // This is a sky observation only if a complete hardware ray missed.
        light=sampleSkyPrefilter(pc.sky,dir,0);
        return false;
    }
    if(!hit.front && hit.instance<*(uint*)pc.bindings) {
        uint material=((RayBinding*)pc.bindings)[hit.instance+1].material;
        GpuMaterial m=((GpuMaterial*)cam.cull_materials_bda)[material];
        if((m.extra_slots.w&MAT_FLAG_DOUBLE_SIDED)==0u)return false;
    }
    return decodeHit(cam,hit,origin,dir,s,screen,light);
#else
    screen=screenRay(cam,origin,dir,extent,s,light);
    if(screen)incrementCounter(viewFeedback(cam),FB_WC_SCREEN_FIRST);
    return screen;
#endif
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_place(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint frame=cam.screen_and_counts.w;
    uint2 size=cam.screen_and_counts.xy;
    uint2 grid=(size+WC_TILE-1u)/WC_TILE;
    if(any(id.xy>=grid))return;
    uint index=id.y*grid.x+id.x;
    WorldVertex* vertices=(WorldVertex*)pc.vertices+index*WC_BOUNCES;
    uint2 px=min(id.xy*WC_TILE+uint2(blueSample(pc.noise,id.xy,frame)*WC_TILE),size-1u);
    Surface from;
    bool valid=loadSurface(cam,px,from);
    float3 random=pcg16(worldDimension(id.xy,frame,0,WORLD_SEED_LOBE));
    float3 dir=0,n=0;
    if(valid)dir=unpackDirection16(packDirection16(seedDirection(cam,from,px,random,n)));
    // Unrolled 2-bounce path: Bounce 0 is always non-terminal (WC_BOUNCES == 2), Bounce 1 is
    // always terminal (eliminating dead WORLD_CONTINUE RNG, dead cosineConcentric, and dead
    // reserveWorldSlot on Bounce 1).
    static_assert(WC_BOUNCES == 2u, "unrolled WorldCache bounce trace assumes WC_BOUNCES == 2");
    WorldVertex v0 = (WorldVertex)0;
    WorldVertex v1 = (WorldVertex)0;
    if (valid) {
        float3 origin0 = worldRayOrigin(from.p, n, dir, true);
        float3 direct0;
        bool screen0;
        Surface hit0;
        if (queryWorldSurface(cam, origin0, dir, hit0, screen0, direct0)) {
            v0 = observeVertex(cam, hit0, screen0, direct0, false);
            float2 u0 = pcg16(worldDimension(id.xy, frame, 0u, WORLD_DIRECTION)).xy;
            float3 dir1 = cosineConcentric(hit0.ng, u0);
            float3 origin1 = worldRayOrigin(hit0.p, hit0.ng, dir1, false);
            float3 direct1;
            bool screen1;
            Surface hit1;
            if (queryWorldSurface(cam, origin1, dir1, hit1, screen1, direct1)) {
                v1 = observeVertex(cam, hit1, screen1, direct1, true);
            } else {
                v1.outgoingDirect = packRadiance(direct1);
            }
        } else {
            v0.outgoingDirect = packRadiance(direct0);
        }
    }
    vertices[0] = v0;
    vertices[1] = v1;
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_direct(uint3 id:SV_DispatchThreadID) {
    uint i=linearThread64(id);
    if(i>=vertexCount())return;
    WorldVertex* vertices=(WorldVertex*)pc.vertices;
    WorldVertex v=vertices[i];
    if((v.info&WC_VERTEX_VALID)==0u)return;
    bool terminal=(v.info&WC_TERMINAL)!=0u;
    if(!terminal && (v.info&WC_VERTEX_OWNER)!=0u) {
        uint s=vertexSlot(v);
        if(s<WC_SLOTS && worldRows(pc.cache)[s]==0u) worldKeys(pc.cache)[s]=0u;
    }
#ifdef USE_RAY_QUERY
    if((v.info&WC_VERTEX_SCREEN)==0) {
        if(terminal) {
            // Skip shading if this terminal bounce already has a valid cached WorldCache entry.
            if(vertexSlot(v)!=WC_SLOT_MASK) {
                uint other=findWorldRow(pc.cache,v.surface);
                if(other<WC_CAPACITY) {
                    RadianceRecord old=lightRecords(pc.cache)[other];
                    if(old.samples!=0 && old.lights==v.lights && old.outgoing!=0 &&
                       sameSurface(v.surface,surfaceRecords(pc.cache)[other]))
                        return;
                }
            }
        }
        GpuCamera cam=*(GpuCamera*)pc.camera;
        SurfaceRecord s=v.surface;
        float3 direct=diffuseHitLighting(cam,pc.tlas,recordPosition(cam,s),
            unpackDirection16(s.normal),unpackDirection16(v.normal),unpackRadiance(s.albedo),unpackRadiance(s.emission),i);
        vertices[i].outgoingDirect=packRadiance(direct);
    }
#endif
}
