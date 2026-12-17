import common;
#include "air_segment.slang"
#include "bsdf.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"
#include "surface_trace.slang"
#include "world_cache.slang"
#include "radiance_cache.slang"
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
    if(!closestSurfaceFrom(cam,pc.bindings,pc.tlas,origin,dir,rcMinimum(level),RC_EXTENT,hit)) {
        incrementCounter(pc.feedback,FB_RC_SKY);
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
    SampleSequence filter={cam.screen_and_counts.w,mixBits(path)};
    RadianceRecord l=(RadianceRecord)0;
    bool cached=pc.cache!=0 && any(target.diffuse>0)
        && readFilteredCache(cam,pc.cache,describe(cam,target),l,filter.sobol(0));
    float3 value;
    if(screen){
        value=direct;
        if(cached)value+=target.diffuse*unpackRadiance(l.incoming);
        incrementCounter(pc.feedback,FB_RC_SCREEN);
    }else if(cached){
        value=unpackRadiance(l.outgoing);
        incrementCounter(pc.feedback,FB_RC_WORLD);
    }else {
        value=diffuseHitLighting<true>(cam,pc.tlas,pc.bindings,
            target.p,target.ng,target.n,target.diffuse,target.emission,path);
    }
    result.bounce=packRadiance(limitRadiance(value));
    if(!cached)result.sky=packRadiance(target.diffuse*evalSkyLightSH(pc.skySh,target.n));
    return result;
}

groupshared RcCell sharedCell;
groupshared float3 baseSignal[RC_BASE];
#include "sampling/budget.slang"
groupshared uint previousStamps[RC_BASE];
groupshared uint selected[RC_REFINEMENTS];

uint refinementPriority(uint slot,uint lane,uint mask,uint tick,uint last) {
    float3 d=rcLayout.baseDirection(lane);
    float response=0;
    [loop]while(mask!=0) {
        uint bit=firstbitlow(mask);
        mask&=mask-1u;
        response=max(response,dot(d,equalAreaCenter(bit,4)));
    }
    float3 current=baseSignal[lane];
    float3 x=baseSignal[lane^1u];
    float3 y=baseSignal[lane^RC_BASE_RES];
    float edge=max(abs(current.y-x.y),abs(current.y-y.y));
    float contrast=max(abs(current.x-x.x),abs(current.x-y.x));
    float detail=saturate(2.0*edge)+saturate(contrast);
    float light=sqrt(current.x);
    // Dark directions eventually get visits too. Two reserved blocks
    // walk all 64 parents in 32 updates, independent of their priority.
    float refresh=last==0?1:saturate(float(tick+1u-last)/16);
    float score=(0.1+response)*(0.05+light+0.5*detail)*(0.3+0.7*refresh)+current.z;
    uint rotation=(2u*sharedCell.updates+mixBits(slot))&63u;
    if(((lane-rotation)&63u)<2u)score+=64;
    return (uint(score*65536.0)<<6u)|lane;
}

RcRay updateDirection(GpuCamera cam,float3 center,float3 direction,uint level,RcRay old,uint age,uint path) {
    RcRay ray=traceDirection(cam,center,direction,level,path);
    if(age>0 && age<=RC_TTL && ray.depthKey!=0 && ray.depthKey!=65535u &&
       (old.depthKey>>16)==(ray.depthKey>>16) && old.depthKey!=0 && old.depthKey!=65535u &&
       abs(rcDepth(old)-rcDepth(ray))<0.12*rcStep(level)) {
        ProbeUpdate step=probeUpdate(1,sharedCell.updates,6,1);
        float alpha=max(step.fraction(),saturate(float(age)/24.0));
        ray.bounce=packRadiance(lerp(unpackRadiance(old.bounce),unpackRadiance(ray.bounce),alpha));
    }
    return ray;
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_trace(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    uint slot=rcQueue()[group.x];
    if(lane==0)sharedCell=rcCells(pc.data)[slot];
    GroupMemoryBarrierWithGroupSync();
    GpuCamera cam=*(GpuCamera*)pc.camera;
    RcCell cell=sharedCell;
    uint now=cam.screen_and_counts.w;
    uint level=slot/RC_CELLS;
    float3 center=rcLocation(cam,cell.cell,level);
    bool cold=cell.updates==0;
    RcPage* page=rcPage(pc.data,cell.page);
    previousStamps[lane]=cold?0u:page->stamp[lane];
    if(cold)page->stamp[lane]=0;
    // Keep a single compiled copy of the material and ray-query path.
    // Batch zero fills the entire initial sphere or rotates one quarter.
    // Subsequent batches trace 4x4 leaves in the selected parent cells.
    [loop]for(uint batch=0;batch<=RC_REFINEMENTS/4;batch++) {
        if(batch==1) {
            GroupMemoryBarrierWithGroupSync();
            uint mask=rcDemand()[slot]&65535u;
            uint key=refinementPriority(slot,lane,mask,now,previousStamps[lane]);
            uint rank=rank64(key,lane);
            if(rank<RC_REFINEMENTS)selected[rank]=lane;
            GroupMemoryBarrierWithGroupSync();
        }
        bool base=batch==0;
        uint parent=lane;
        if(!base)parent=selected[(batch-1u)*4u+lane/16u];
        uint rayIndex=base?lane:rcLayout.child(parent,lane%16u);
        float3 direction=base?rcLayout.baseDirection(lane):rcLayout.direction(rayIndex);
        uint last=previousStamps[parent];
        uint age=base?(cold?0:now-cell.frame):(last==0?0:now+1u-last);
        RcRay ray=(RcRay)0;
        if(age>0)ray=base?page->coarse[lane]:page->fine[rayIndex];
        bool rotate=((lane+mixBits(slot))&3u)==(cell.updates&3u);
        if(!base || cold || rotate) {
            // Refinement priority can move the same texel to another batch.
            // Keep base and fine texels in non-overlapping ranges.
            uint path=mixBits(slot)^(base?RC_RAYS+rayIndex:rayIndex);
            ray=updateDirection(cam,center,direction,level,ray,age,path);
            if(base)page->coarse[lane]=ray;
            else page->fine[rayIndex]=ray;
            incrementCounter(pc.feedback,base?FB_RC_COARSE:FB_RC_REFINED);
        }
        if(base) {
            float depth=ray.depthKey==0?RC_EXTENT:rcDepth(ray);
            baseSignal[lane]=float3(lightLuma(unpackRadiance(ray.bounce)),log2(1+depth),
                                    ray.depthKey==65535u?1.5:0.0);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if(lane<RC_REFINEMENTS)page->stamp[selected[lane]]=now+1u;
    if(lane==0) {
        cell.frame=now;
        cell.updates=cell.updates==0xffffffffu?1u:cell.updates+1u;
        rcCells(pc.data)[slot]=cell;
        rcReady(pc.data)[slot]=cell.page;
    }
}
