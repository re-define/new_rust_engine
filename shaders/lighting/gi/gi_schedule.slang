#include "sampling/distribution.slang"
#include "sampling/budget.slang"

groupshared DiffuseSH sharedBrdf;
groupshared float2 waveTotals[8];
groupshared uint scheduleWaves;
groupshared uint ranked[PROBE_RAYS];
groupshared uint groupOffset;
groupshared ProbeHistory sharedHistory;

float2 groupTotal(float2 value,uint lane) {
    if(lane==0)scheduleWaves=0;
    float2 sum=WaveActiveSum(value);
    GroupMemoryBarrierWithGroupSync();
    if(WaveIsFirstLane()) {
        uint slot;
        InterlockedAdd(scheduleWaves,1u,slot);
        waveTotals[slot]=sum;
    }
    GroupMemoryBarrierWithGroupSync();
    float2 total=waveTotals[0];
    [loop]for(uint j=1;j<scheduleWaves;j++)total+=waveTotals[j];
    return total;
}

// Use one stable total order. Donors sort last. A split replaces the
// original sample plus three donors by all four children of its stratum.
uint2 refineDirection(uint lane,float density) {
    bool donor=canDonate(density);
    uint priority=donor?0u:1u+uint(round(min(density,64.0)*65536.0));
    uint rank=rank64((priority<<6u)|(63u-lane),lane);
    ranked[rank]=lane;
    GroupMemoryBarrierWithGroupSync();
    uint reverse=63-rank;
    uint target=donor?reverse/3u:rank;
    if(target>=16)return uint2(lane,0);
    if(sampleKeys[ranked[61u-3u*target]]<64u &&
            sampleKeys[ranked[target]]>=64u) {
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
groupshared RcRegion sharedRcRegion;
groupshared uint sharedHasRcRegion;

GuideCorner guideCornerFromRegion(GpuCamera cam,RcRegion r,uint index) {
    GuideCorner tap=(GuideCorner)0;
    int3 offset=rcCorner(index);
    int3 coord=r.cell+offset;
    tap.weight=probeTrilinear(r.fraction,offset);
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
        RcRay entry=rcSample(rcPage(pc.directional,tap.physical),ray,sampleDir);
        if(entry.depthKey==65535u)continue;
        float y=0;
        if(entry.depthKey!=0) {
            float3 hit=tap.origin+sampleDir*rcDepth(entry);
            if(rcLightTag(cam,hit)!=(entry.depthKey>>16))continue;
            y=lightLuma(unpackRadiance(entry.bounce)+unpackRadiance(entry.sky));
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
    if(p.depth<=0)return;
    uint64_t fb=viewFeedback(cam);
    if(lane==0) {
        RcRegion r=(RcRegion)0;
        sharedHasRcRegion=(pc.directional!=0 && rcRegion(cam,p.position,r))?1u:0u;
        sharedRcRegion=r;
        sharedBrdf=probeDistributions(pc.rayLights)[index];
        sharedBrdf.first.w=abs(sharedBrdf.first.w);
    }
    GroupMemoryBarrierWithGroupSync();
    if(lane<8) {
        guideCorners[lane]=sharedHasRcRegion!=0
            ? guideCornerFromRegion(cam,sharedRcRegion,lane)
            : (GuideCorner)0;
    }
    GroupMemoryBarrierWithGroupSync();
    if(lane==0) {
        ProbeHistory h=probeHistory(cam,p,grid);
        h.covered=1;
        [unroll]for(uint k=0;k<8;k++)h.covered&=uint(guideCorners[k].physical!=0);
        sharedHistory=h;
    }
    GroupMemoryBarrierWithGroupSync();
    float3 d=screenLayout.baseDirection(lane);
    float brdf=0.25*diffuseDensity(sharedBrdf,d);
    float2 prior=directionalPrior(lane,sharedHistory);
    float2 distant=0;
    if(pc.directional!=0 && prior.y<1)
        distant=farGuide(cam,d);
    accumulateCounter(fb,FB_GI_LIT_HISTORY,uint(prior.y>0));
    accumulateCounter(fb,FB_GI_LIT_FAR,uint(distant.y>0));
    accumulateCounter(fb,FB_GI_LIT_MIXED,uint(prior.y>0 && distant.y>0));
    // Fuse normalized history prior and normalized far-field guide. Any
    // unobserved direction falls back to this probe's own scene-scale mean
    // observed luminance rather than a hardcoded constant.
    bool hasPrior=prior.y>0.0;
    bool hasFar=distant.y>0.0;
    float farMean=hasFar?(distant.x/distant.y):0.0;
    float observed=hasPrior
        ?(hasFar?lerp(farMean,prior.x,prior.y):prior.x)
        :farMean;
    float hasObs=(hasPrior || hasFar)?1.0:0.0;
    float2 obsTotal=groupTotal(float2(hasObs*observed,hasObs),lane);
    float meanLight=obsTotal.y>0.0?(obsTotal.x/obsTotal.y):1.0;
    float light=hasObs>0.0?observed:meanLight;
    float density=jointDensity(brdf,light,meanLight);
    uint2 leaf=refineDirection(lane,density);
    accumulateCounter(fb,FB_GI_SPLIT,leaf.y==1?1u:0u);

    // A split consumes exactly three low-PDF cells. Every probe retains
    // its 64-ray budget, including the back hemisphere and foliage.
    uint* queue=(uint*)pc.work;
    if(lane==0) {
        probes[index].phaseOrGuide=probePhase(cam,p,grid,pc.noise);
        uint base=reserveJobs64(queue,PROBE_RAYS);
        groupOffset=base;
        // Coverage requires eight valid corners from this exact region.
        uint flags=p.flagsAndSpeed;
        if(sharedHistory.covered!=0)flags|=coveredProbeFlags(sharedRcRegion.level);
        probes[index].firstRay=base;
        probes[index].flagsAndSpeed=flags|packPair(float2(0,sharedHistory.speed));
        incrementCounter(fb,index<uniformCount(grid)?FB_GI_PRIMARY:FB_GI_EDGE);
    }
    GroupMemoryBarrierWithGroupSync();
    queue[4+groupOffset+lane]=rayJob(index,leaf.x,leaf.y);
}
