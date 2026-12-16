import common;
#include "air_segment.slang"
#include "bsdf.slang"
#include "light_sampling.slang"
#include "surface_trace.slang"
#include "world_cache.slang"
#include "radiance_cache.slang"
#include "radiance_push.slang"
#define USE_RAY_QUERY 1
#include "ray_query.slang"
#include "ray_coverage.slang"
#include "material_eval.slang"
#include "ray_surface.slang"
#include "gi_surface.slang"

// Each workgroup owns one octahedral tile. Store direct plus diffuse
// interreflection separately from sky irradiance for reflection consumers.
RcRay traceDirection(GpuCamera cam,float3 origin,float3 dir,uint level) {
    RcRay result=(RcRay)0;
    RayHit hit;
    if(!closestSurfaceFrom(cam,pc.bindings,pc.tlas,origin,dir,rcMinimum(level),RC_EXTENT,hit)) {
        countCache(pc.feedback,FB_RC_SKY);
        return result;
    }
    result.depthKey=rcDepthKey(cam,origin+dir*hit.t,hit.t);
    bool screen;
    Surface target;
    float3 direct;
    if(!decodeHit(cam,hit,origin,dir,target,screen,direct))return result;
    // Keep skinned or moving geometry out of the persistent far field.
    // A reserved depth invalidates just this direction until its refresh.
    if(target.moving){result.depthKey=65535u; return result;}
    RadianceRecord l;
    bool cached=pc.cache!=0 && any(target.diffuse>0)
        && readCache(cam,pc.cache,describe(cam,target),l);
    float3 value;
    if(screen){
        value=direct;
        if(cached)value+=target.diffuse*unpackRadiance(l.incoming);
        countCache(pc.feedback,FB_RC_SCREEN);
    }else if(cached){
        value=unpackRadiance(l.outgoing);
        countCache(pc.feedback,FB_RC_WORLD);
    }else {
        value=diffuseHitLighting(cam,pc.tlas,pc.bindings,target.p,target.ng,target.n,target.diffuse,target.emission);
    }
    result.bounce=packRadiance(limitRadiance(value));
    result.sky=packRadiance(target.diffuse*evalSkyLightSH(pc.skySh,target.n));
    return result;
}

groupshared RcCell sharedCell;
[shader("compute")]
[numthreads(64,1,1)]
void cs_trace(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    uint slot=rcQueue()[group.x];
    if(lane==0)sharedCell=rcCells(pc.data)[slot];
    GroupMemoryBarrierWithGroupSync();
    GpuCamera cam=*(GpuCamera*)pc.camera;
    RcCell cell=sharedCell;
    uint level=slot/RC_CELLS;
    float3 center=rcLocation(cam,cell.cell,level);
    RcRay ray=traceDirection(cam,center,rcDirection(lane),level);
    RcRay* tile=rcTile(pc.data,slot);
    if(cell.updates>0 && ray.depthKey!=0) {
        RcRay old=tile[lane];
        // Never average two unrelated depth layers or keep a newly
        // occluded miss alive. High age also weakens the prior.
        uint age=cam.screen_and_counts.w-cell.frame;
        if((old.depthKey>>16)==(ray.depthKey>>16) && old.depthKey!=0 &&
           abs(rcDepth(old)-rcDepth(ray))<0.12*rcStep(level)) {
            float alpha=max(1.0/float(cell.updates+1),saturate(float(age)/24.0));
            ray.bounce=packRadiance(lerp(unpackRadiance(old.bounce),unpackRadiance(ray.bounce),alpha));
        }
    }
    tile[lane]=ray;
    if(lane==0){
        cell.frame=cam.screen_and_counts.w;
        cell.updates=min(cell.updates+1,6u);
        rcCells(pc.data)[slot]=cell;
        rcReady(pc.data)[slot]=1;
    }
}
