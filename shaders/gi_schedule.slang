#include "sampling/distribution.slang"
#include "sampling/budget.slang"

groupshared DiffuseSH normals[PROBE_RAYS];
groupshared float2 energies[PROBE_RAYS];
groupshared uint ranked[PROBE_RAYS];
groupshared uint localCount,groupOffset;
groupshared ProbeHistory sharedHistory;

// Reject unrelated depth layers before projecting the local normal field.
// The seed itself guarantees support even on a wire or a silhouette.
DiffuseSH neighborSH(GpuCamera cam,Probe p,uint lane) {
    uint2 extent=cam.screen_and_counts.xy;
    int2 px=int2(seedPixel(p,extent.x))+2*int2(lane&7,lane>>3)-8;
    if(lane==36)return projectDiffuse(p.normal.xyz,1);
    Surface s;
    if(any(px<0) || any(px>=int2(extent)) || !loadSurface(cam,uint2(px),s) || !any(s.diffuse>0))
        return (DiffuseSH)0;
    float3 d=s.p-p.position.xyz;
    float width=probeWidth(cam,p.normal.w);
    float plane=max(abs(dot(d,p.normal.xyz)),abs(dot(d,s.n)));
    float w=saturate(1-plane/max(0.008,0.15*width));
    w*=saturate(1-dot(d,d)/(2.25*width*width));
    w*=saturate(2*dot(p.normal.xyz,s.n));
    return projectDiffuse(s.n,w);
}

float2 groupTotal(float2 value,uint lane) {
    energies[lane]=value;
    GroupMemoryBarrierWithGroupSync();
    [unroll]for(uint step=32;step!=0;step>>=1) {
        if(lane<step)energies[lane]+=energies[lane+step];
        GroupMemoryBarrierWithGroupSync();
    }
    return energies[0];
}

// Use one stable total order. Donors sort last. A split replaces the
// original sample plus three donors by all four children of its stratum.
uint2 refineDirection(uint lane,float density,float cosine) {
    bool donor=canDonate(cosine,density);
    uint priority=donor?0u:1u+uint(round(min(density,64.0)*65536.0));
    uint rank=rank64((priority<<6u)|(63u-lane),lane);
    ranked[rank]=lane;
    GroupMemoryBarrierWithGroupSync();
    uint reverse=63-rank;
    uint target=donor?reverse/3u:rank;
    if(target>=16)return uint2(lane,0);
    if(sampleKeys[ranked[61u-3u*target]]<64u &&
            sampleKeys[ranked[target]]>=(65537u<<6u)) {
        return uint2(ranked[target],donor?2u+reverse%3u:1u);
    }
    return uint2(lane,0);
}

// Cache the trilinear footprint once per workgroup. Every lane samples
// a different direction from these pages. This guide does not resolve hits.
struct GuideCorner {
    float3 origin;
    float weight;
    uint physical;
};
groupshared GuideCorner guideCorners[8];

GuideCorner guideCorner(GpuCamera cam,float3 p,uint index) {
    GuideCorner tap=(GuideCorner)0;
    RcRegion r;
    if(pc.directional==0 || !rcRegion(cam,p,r))return tap;
    int3 offset=rcCorner(index);
    int3 coord=r.cell+offset;
    float3 w=1-abs(float3(offset)-r.fraction);
    tap.weight=w.x*w.y*w.z;
    tap.origin=rcLocation(cam,coord,r.level);
    tap.physical=rcReady(pc.directional)[rcIndex(coord,r.level)];
    return tap;
}

// x is confidence-weighted luminance, y is the observed probability mass.
// Validate exact hit lighting separately during tracing. A stale direction
// or unallocated page is unknown; a verified sky miss has zero bounce.
float2 farGuide(GpuCamera cam,float3 dir) {
    uint ray=rcLayout.directionIndex(dir);
    float2 result=0;
    [loop]for(uint i=0;i<8;i++) {
        GuideCorner tap=guideCorners[i];
        if(tap.physical==0 || tap.weight<0.001)continue;
        float3 sampleDir;
        RcRay entry=rcSample(rcPage(pc.directional,tap.physical),ray,cam.screen_and_counts.w,sampleDir);
        if(entry.depthKey==65535u)continue;
        float y=0;
        if(entry.depthKey!=0) {
            float3 hit=tap.origin+sampleDir*rcDepth(entry);
            if(rcLightTag(cam,hit)!=(entry.depthKey>>16))continue;
            y=lightLuma(unpackRadiance(entry.bounce));
        }
        result+=tap.weight*float2(y,1);
    }
    return result;
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_schedule(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint index=linearGroup(group);
    if(index>=probeCapacity(grid))return;
    Probe* probes=(Probe*)pc.probes;
    Probe p=probes[index];
    if(p.normal.w<=0)return;
    uint64_t fb=viewFeedback(cam);
    if(lane<8)guideCorners[lane]=guideCorner(cam,p.position.xyz,lane);
    if(lane==0)localCount=0;
    normals[lane]=neighborSH(cam,p,lane);
    GroupMemoryBarrierWithGroupSync();
    if(lane==0) {
        ProbeHistory h=probeHistory(cam,p,grid);
        h.covered=1;
        [unroll]for(uint k=0;k<8;k++)h.covered&=uint(guideCorners[k].physical!=0);
        sharedHistory=h;
        ((ProbeHistory*)pc.scratch)[index]=h;
    }
    [unroll]for(uint step=32;step!=0;step>>=1) {
        if(lane<step)normals[lane]=addDiffuse(normals[lane],normals[lane+step]);
        GroupMemoryBarrierWithGroupSync();
    }
    float3 d=screenLayout.baseDirection(lane);
    float cosine=dot(p.normal.xyz,d);
    float brdf=diffuseDensity(normals[0],d);
    BinHistory prior=binHistory(lane,sharedHistory);
    float confidence=prior.support>=0.08 && prior.distance>0 ? prior.coverage : 0;
    float2 field=float2(lightLuma(prior.value.rgb),1)*confidence;
    float2 distant=0;
    if(pc.directional!=0 && cosine>0 && confidence<1)
        distant=(1-confidence)*farGuide(cam,d);
    field+=distant;
    accumulateCounter(fb,FB_GI_LIT_HISTORY,uint(confidence>0));
    accumulateCounter(fb,FB_GI_LIT_FAR,uint(distant.y>0));
    accumulateCounter(fb,FB_GI_LIT_MIXED,uint(confidence>0 && distant.y>0));
    float density=probeDensity(brdf,field,groupTotal(field,lane));
    uint2 leaf=refineDirection(lane,density,cosine);
    accumulateCounter(fb,FB_GI_SPLIT,leaf.y==1?1u:0u);

    // Compact useful leaves before the expensive ray kernel. Subgroups
    // reserve a range inside this probe, then lane zero reserves once
    // globally. Neither reduction assumes a device subgroup width.
    float3 dir=probeRay(leaf.x,leaf.y,probePhase(cam,p,index,grid,pc.noise));
    uint active=uint(dot(dir,p.normal.xyz)>0);
    uint live=WaveActiveSum(active);
    uint rank=WavePrefixSum(active);
    uint start=0;
    if(WaveIsFirstLane())InterlockedAdd(localCount,live,start);
    rank+=WaveReadLaneFirst(start);
    GroupMemoryBarrierWithGroupSync();
    uint* queue=(uint*)pc.work;
    if(lane==0) {
        uint base=reserveJobs64(queue,localCount);
        groupOffset=base;
        probes[index].radiance.yz=asfloat(uint2(base|(sharedHistory.covered<<31),localCount));
        incrementCounter(fb,index<uniformCount(grid)?FB_GI_PRIMARY:FB_GI_EDGE);
        accumulateCounter(fb,FB_GI_SAVED_RAYS,PROBE_RAYS-localCount);
    }
    GroupMemoryBarrierWithGroupSync();
    if(active!=0)queue[4+groupOffset+rank]=rayJob(index,leaf.x,leaf.y);
}
