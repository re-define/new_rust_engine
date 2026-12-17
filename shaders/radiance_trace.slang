import common;
#include "air_segment.slang"
#include "bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "surface_trace.slang"
#include "world_cache.slang"
#include "probe_volume.slang"
#include "radiance_push.slang"
#define USE_RAY_QUERY 1
#include "ray_query.slang"
#include "ray_coverage.slang"
#include "material_eval.slang"
#include "ray_surface.slang"
#include "hit_lighting.slang"
#include "gi_surface.slang"

// Each workgroup owns one octahedral tile. Store direct plus diffuse
// interreflection separately from sky irradiance for reflection consumers.
RcRay traceDirection(GpuCamera cam,float3 origin,float3 dir,uint level,uint path) {
    RcRay result=(RcRay)0;
    RayHit hit;
    if(!closestSurfaceFrom(cam,pc.bindings,pc.tlas,origin,dir,rcMinimum(level),RC_EXTENT,PROBE_CONE,hit)) {
        incrementCounter(pc.feedback,rcMetric(FB_RC_SKY));
        return result;
    }
    result.depthKey=rcDepthKey(cam,origin+dir*hit.t,hit.t);
#ifdef IRRADIANCE_FIELD
    RayBinding binding=((RayBinding*)pc.bindings)[hit.instance+1];
    GpuMaterial material=((GpuMaterial*)cam.cull_materials_bda)[binding.material];
    if((material.extra_slots.w&MAT_FLAG_DOUBLE_SIDED)!=0u)result.depthKey|=FIELD_THIN;
    else if(!hit.front) {
        result.depthKey|=FIELD_BACK;
        return result;
    }
#endif
    bool screen;
    Surface target;
    float3 direct;
    if(!decodeHit(cam,hit,origin,dir,target,screen,direct))return result;
    // Keep skinned or moving geometry out of the persistent far field.
    // A reserved depth invalidates just this direction until its refresh.
    if(target.moving){result.depthKey=65535u; return result;}
    SampleSequence filter={cam.screen_and_counts.w,mixBits(path)};
    RadianceRecord l=(RadianceRecord)0;
    bool cached=pc.cache!=0 && any(target.diffuse>0)
        && readFilteredCache(cam,pc.cache,describe(cam,target),l,filter.sobol(0));
    float3 value;
    if(screen){
        value=direct;
        if(cached)value+=target.diffuse*unpackRadiance(l.incoming);
        incrementCounter(pc.feedback,rcMetric(FB_RC_SCREEN));
    }else if(cached){
        value=unpackRadiance(l.outgoing);
        incrementCounter(pc.feedback,rcMetric(FB_RC_WORLD));
    }else {
        value=diffuseHitLighting<true>(cam,pc.tlas,pc.bindings,
            target.p,target.ng,target.n,target.diffuse,target.emission,path);
    }
    result.bounce=packRadiance(limitRadiance(value));
    if(!cached)result.sky=packRadiance(target.diffuse*evalSkyLightSH(pc.skySh,target.n));
    return result;
}

// A job is one contiguous equal-area tile. Coarse measurements cover
// exactly four final texels; their actual ray direction is in the mask.
[shader("compute")]
[numthreads(8,8,1)]
void cs_trace(uint3 group:SV_GroupID,uint3 local:SV_GroupThreadID) {
    uint work=rcTiles()[4+group.x];
    uint job=work>>8;
    uint parent=(work>>2)&31u;
    bool fine=(work&128u)!=0;
    uint slot=rcJobSlot(job);
    RcCell cell=rcCells(pc.data)[slot];
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint level=slot/RC_CELLS;
    float3 origin=rcLocation(cam,cell.cell,level)+rcOffset(pc.data,cell.page);
    uint2 tile=uint2(parent%RC_TILE_SIDE,parent/RC_TILE_SIDE);
    if(fine)tile=tile*2+(uint2(work,work>>1)&1u);
    uint2 pixel=tile*RC_TILE+local.xy;
    uint side=fine?rcLayout.detailSide:rcLayout.baseSide;
    uint ray=pixel.x+pixel.y*side;
    float3 d=equalAreaCenter(ray,side);
    uint path=mixBits(slot)^(fine?ray:RC_RAYS+ray);
    RcRay sample=traceDirection(cam,origin,d,level,path);
    if(fine)rcRaw(job)[ray]=sample;
    else {
        [unroll]for(uint i=0;i<4;i++)rcRaw(job)[rcLayout.child(ray,i)]=sample;
    }
    incrementCounter(pc.feedback,fine?rcMetric(FB_RC_REFINED):rcMetric(FB_RC_COARSE));
}
