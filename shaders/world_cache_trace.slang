import common;
#include "air_segment.slang"
#include "bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "surface_trace.slang"
#include "world_cache.slang"
#ifdef USE_RAY_QUERY
#include "ray_query.slang"
#include "ray_coverage.slang"
#include "material_eval.slang"
#include "ray_surface.slang"
#include "hit_lighting.slang"
#endif

#include "world_cache_write.slang"
#include "world_cache_push.slang"
#include "gi_surface.slang"

// Only the winner writes the row reference. Wait-free contenders carry
// the bucket slot to a later dispatch that runs after the allocator.
uint reserveWorldSlot(SurfaceRecord s,uint lights) {
    incrementCounter(pc.feedback,FB_CACHE_OFFERS);
    uint hash=surfaceHash(s);
    uint start=bucketStart(hash);
    uint vacant=0;
    [unroll] for(uint k=0;k<WC_WAYS;k++) {
        uint prior;
        InterlockedOr(worldKeys(pc.cache)[start+k],0u,prior);
        if(prior==hash)return start+k;
        if(prior==0)vacant|=1u<<k;
    }
    if(vacant!=(1u<<WC_WAYS)-1)incrementCounter(pc.feedback,FB_WC_COLLISIONS);
    while(vacant!=0) {
        uint slot=start+uint(firstbitlow(vacant));
        vacant&=vacant-1u;
        uint prior;
        InterlockedCompareExchange(worldKeys(pc.cache)[slot],0u,hash,prior);
        if(prior==hash)return slot;
        if(prior!=0)continue;
        uint at;
        InterlockedAdd(allocator()[1],1u,at);
        uint ref=0;
        if(at<allocator()[0]){
            uint row=worldFreeList(pc.cache)[at];
            ref=row+1u;
            RadianceRecord l=(RadianceRecord)0;
            l.lights=lights;
            l.slot=slot;
            lightRecords(pc.cache)[row]=l;
            surfaceRecords(pc.cache)[row]=s;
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
    v.lights=incidentKey(cam,recordPosition(cam,v.surface));
    // A terminal sample measures direct light but has no outgoing query.
    // Don't add a spurious black indirect observation to that surface.
    uint slot=s.moving || terminal?WC_SLOT_MASK:reserveWorldSlot(v.surface,v.lights);
    v.info=slot|WC_VERTEX_VALID|(screen?WC_VERTEX_SCREEN:0);
    v.outgoingDirect=packRadiance(limitRadiance(direct));
    return v;
}

// Query visibility separately from lighting. A valid screen-space hit can
// avoid a TLAS traversal. An off-screen hit may avoid shading via a cache.
bool queryWorldSurface(GpuCamera cam,Surface from,float3 dir,float extent,
                  out Surface s,out bool screen,out float3 light) {
    float3 origin=offsetSurface(from.p,from.ng,dir);
    screen=screenRay(cam,origin,dir,extent,s,light);
    if(screen) {
        incrementCounter(viewFeedback(cam),FB_WC_SCREEN_FIRST);
        return true;
    }
#ifdef USE_RAY_QUERY
    incrementCounter(viewFeedback(cam),FB_WC_HW_RAYS);
    RayHit hit;
    if(!closestSurface(cam,pc.bindings,pc.tlas,origin,dir,extent,hit))return false;
    return decodeHit(cam,hit,origin,dir,s,screen,light);
#else
    return false;
#endif
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_place(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 size=cam.screen_and_counts.xy;
    uint2 grid=(size+7)/8;
    uint cols=(grid.x+pc.phases-1u)/pc.phases;
    if(id.x>=cols || id.y>=grid.y)return;
    uint index=id.y*cols+id.x;
    uint col=rotatingMember(id.x,pc.phases,grid.x,cam.screen_and_counts.w+mixBits(id.y));
    uint2 xy=uint2(col,id.y);
    uint tile=id.y*grid.x+col;
    WorldVertex* vertices=(WorldVertex*)pc.vertices+index*WC_VERTICES;
    uint seed=mixBits(tile)^mixBits(cam.screen_and_counts.w);
    uint2 px=min(xy*8+(uint2(seed,seed>>3)&7u),size-1);
    Surface s;
    bool valid=loadSurface(cam,px,s);
    if(!valid){
        px=min(xy*8+4,size-1);
        valid=loadSurface(cam,px,s);
    }
    float3 direct=0;
    if(valid){
        s.moving=movingReceiver(cam,s.p,px,gTextures[pc.motion].Load(int3(px,0)));
        direct=screenDirect(cam,px);
    }
    bool screen=true;
    [loop] for(uint i=0;i<WC_VERTICES;i++) {
        bool last=i+1==WC_VERTICES;
        WorldVertex v=(WorldVertex)0;
        if(valid) {
            v=observeVertex(cam,s,screen,direct,last);
            if(!last && any(s.diffuse>0)) {
                float3 dir=cosineDirection(s.n,mixBits(seed+0x9e3779b9u*(i+1)));
                Surface target;
                valid=queryWorldSurface(cam,s,dir,60.0,target,screen,direct);
                s=target;
            }else valid=false;
        }
        vertices[i]=v;
    }
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_direct(uint3 id:SV_DispatchThreadID) {
    uint i=id.x;
    if(i>=pc.paths*WC_VERTICES)return;
    WorldVertex* vertices=(WorldVertex*)pc.vertices;
    WorldVertex v=vertices[i];
    if((v.info&WC_VERTEX_VALID)==0)return;
    if((v.info&WC_VERTEX_OWNER)!=0 && worldRows(pc.cache)[vertexSlot(v)]==0)
        worldKeys(pc.cache)[vertexSlot(v)]=0;
#ifdef USE_RAY_QUERY
    if((v.info&WC_VERTEX_SCREEN)==0) {
        GpuCamera cam=*(GpuCamera*)pc.camera;
        SurfaceRecord s=v.surface;
        float3 direct=diffuseHitLighting<true>(cam,pc.tlas,pc.bindings,recordPosition(cam,s),
            unpackDirection16(s.normal),unpackDirection16(v.normal),unpackRadiance(s.albedo),unpackRadiance(s.emission),i);
        vertices[i].outgoingDirect=packRadiance(limitRadiance(direct));
    }
#endif
}
