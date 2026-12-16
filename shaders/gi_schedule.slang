#include "probe_pdf.slang"

groupshared DiffuseSH normals[PROBE_RAYS];
groupshared float energies[PROBE_RAYS];
groupshared uint rankKeys[PROBE_RAYS];
groupshared uint ranked[PROBE_RAYS];
groupshared uint localCount,groupOffset;
groupshared ProbeHistory sharedHistory;
groupshared BinHistory guides[PROBE_BINS];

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

float groupTotal(float value,uint lane) {
    energies[lane]=value;
    GroupMemoryBarrierWithGroupSync();
    [unroll]for(uint step=32;step!=0;step>>=1) {
        if(lane<step)energies[lane]+=energies[lane+step];
        GroupMemoryBarrierWithGroupSync();
    }
    float result=energies[0];
    GroupMemoryBarrierWithGroupSync();
    return result;
}

// Use one stable total order. Donors sort last. A split replaces the
// original sample plus three donors by all four children of its stratum.
uint2 refineDirection(uint lane,float pdf,float cosine) {
    float density=pdf*PROBE_RAYS;
    bool donor=canDonate(cosine,density);
    uint priority=donor?0u:1u+uint(round(min(density,64.0)*65536.0));
    rankKeys[lane]=(priority<<6u)|(63u-lane);
    GroupMemoryBarrierWithGroupSync();
    uint rank=0;
    [unroll]for(uint i=0;i<PROBE_RAYS;i++)rank+=uint(rankKeys[i]>rankKeys[lane]);
    ranked[rank]=lane;
    GroupMemoryBarrierWithGroupSync();
    uint reverse=63-rank;
    uint target=donor?reverse/3u:rank;
    if(target>=16)return uint2(lane,0);
    if(rankKeys[ranked[61u-3u*target]]<64u &&
            rankKeys[ranked[target]]>=(65537u<<6u)) {
        return uint2(ranked[target],donor?2u+reverse%3u:1u);
    }
    return uint2(lane,0);
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_schedule(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint index=linearGroup(group);
    if(index>=grid.x*grid.y*2)return;
    Probe* probes=(Probe*)pc.probes;
    Probe p=probes[index];
    if(p.normal.w<=0)return;
    uint64_t fb=viewFeedback(cam);
    if(lane==0) {
        localCount=0;
        ProbeHistory h=probeHistory(cam,p,grid);
        RcRegion region;
        h.covered=uint(rcCovered(cam,pc.directional,p.position.xyz,region));
        sharedHistory=h;
        ((ProbeHistory*)pc.scratch)[index]=h;
    }
    normals[lane]=neighborSH(cam,p,lane);
    GroupMemoryBarrierWithGroupSync();
    if(lane<PROBE_BINS)guides[lane]=binHistory(lane,sharedHistory);
    [unroll]for(uint step=32;step!=0;step>>=1) {
        if(lane<step)normals[lane]=addDiffuse(normals[lane],normals[lane+step]);
        GroupMemoryBarrierWithGroupSync();
    }
    float3 d=equalAreaCenter(lane,PROBE_TRACE_SIDE);
    float cosine=dot(p.normal.xyz,d);
    float brdf=diffuseDensity(normals[0],d);
    BinHistory prior=guides[cellBin(lane)];
    bool recent=prior.support>=0.08 && prior.distance>0;
    float3 value=prior.value.rgb;
    bool distant=false;
    if(!recent && cosine>0)distant=farGuide(cam,p.position.xyz,d,value);
    sumCache(fb,FB_GI_LIT_HISTORY,recent?1u:0u);
    sumCache(fb,FB_GI_LIT_FAR,distant?1u:0u);
    float light=lightingDensity(value);
    float meanLight=groupTotal(light,lane)/PROBE_RAYS;
    float weight=jointDensity(brdf,light,meanLight);
    float pdf=weight/max(groupTotal(weight,lane),1.e-6);
    uint2 leaf=refineDirection(lane,pdf,cosine);
    sumCache(fb,FB_GI_SPLIT,leaf.y==1?1u:0u);

    // Compact useful leaves before the expensive ray kernel. Subgroups
    // reserve a range inside this probe, then lane zero reserves once
    // globally. Neither reduction assumes a device subgroup width.
    float3 dir=probeRay(leaf.x,leaf.y,probePhase(cam,index,grid,pc.noise));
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
        countCache(fb,(index&1u)==0?FB_GI_PRIMARY:FB_GI_EDGE);
        sumCache(fb,FB_GI_SAVED_RAYS,PROBE_RAYS-localCount);
    }
    GroupMemoryBarrierWithGroupSync();
    if(active!=0)queue[4+groupOffset+rank]=rayJob(index,leaf.x,leaf.y);
}
