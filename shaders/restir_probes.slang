import common;
#include "sampling/distribution.slang"
#include "sampling/phase.slang"
#include "sampling/validation.slang"
#include "sampling/metrics.slang"
#include "probe_support.slang"
#include "probe_directions.slang"

struct ProbeResamplePush {
    uint64_t camera,seeds,work,reprojection,atlas,previous,current,phases;
    uint noise,pad;
};
[[vk::push_constant]] ConstantBuffer<ProbeResamplePush> pc;

// All candidates are sampled in the same unsplit equal-area cell. Use a
// bounded local gradient in that cell, including new directions with no
// history. The previous radiance never enters the measured color.
struct CellGuide {
    float3 n;
    uint cell;
    float2 gradient;
    float target(uint phase) {
        float2 u=decodePhase(phase);
        float light=clamp(1+dot(u-0.5,gradient),0.5,2.0);
        float cosine=dot(n,screenLayout.jitteredBase(cell,u));
        return max(0.06,cosine)*light;
    }
};

bool stableBin(DirectionBin bin) {
    return hitDistance(bin)>0 && unpackPair(bin.support).y>0;
}

CellGuide makeGuide(float3 n,uint cell,uint anchor) {
    CellGuide g;
    g.n=n;
    g.cell=cell;
    g.gradient=0;
    if(anchor==~0u)return g;
    DirectionTile* tiles=directionTiles(pc.atlas);
    float center=lightingDensity(unpackRadiance(tiles[anchor].bins[cell].color));
    int2 p=int2(cell%PROBE_TRACE_SIDE,cell/PROBE_TRACE_SIDE);
    const int2 offsets[4]={int2(-1,0),int2(1,0),int2(0,-1),int2(0,1)};
    float4 taps;
    [unroll]for(uint i=0;i<4;i++) {
        uint q=equalAreaNeighbor(p+offsets[i],PROBE_TRACE_SIDE);
        DirectionBin b=tiles[anchor].bins[q];
        taps[i]=stableBin(b)?lightingDensity(unpackRadiance(b.color)):center;
    }
    g.gradient=clamp((taps.yw-taps.xz)*0.5/max(center,0.03),-1.0,1.0);
    return g;
}

// The atlas correspondence already checks the old surface, motion, depth,
// material and lighting. Rank by geometry only, independent of the sample.
uint2 supportingSlots(ProbeHistory h,uint bin) {
    uint2 slots=~0u;
    if(pc.atlas==0 || h.motion>0 || h.confidence<=0)return slots;
    float2 best=0;
    [unroll]for(uint k=0;k<4;k++) {
        float w=h.weights[k];
        if(w<0.04 || !stableBin(directionTiles(pc.atlas)[h.slots[k]].bins[bin]))continue;
        if(w>best.x) {
            best=float2(w,best.x);
            slots=uint2(h.slots[k],slots.x);
        } else if(w>best.y) {
            best.y=w;
            slots.y=h.slots[k];
        }
    }
    return slots;
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_main(uint3 tid:SV_DispatchThreadID) {
    uint index=linearThread64(tid);
    if(index>=((uint*)pc.work)[3])return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint3 job=decodeJob(((uint*)pc.work)[4+index]);
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint2* outPhase=(uint2*)pc.phases;
    Probe p=((Probe*)pc.seeds)[job.x];
    float3 n=p.normal.xyz;
    // Do not cross child boundaries or change the conditional distribution
    // of horizon cells after back-facing jobs have already been compacted.
    if(job.z!=0 || dot(n,screenLayout.baseDirection(job.y))<=0.5) {
        outPhase[index]=0;
        return;
    }
    uint frame=cam.screen_and_counts.w;
    uint slot=job.x*PROBE_RAYS+job.y;
    ProbeHistory h=((ProbeHistory*)pc.reprojection)[job.x];
    uint2 sources=supportingSlots(h,job.y);
    CellGuide guide=makeGuide(n,job.y,sources.x);
    SampleSequence seq={frame,mixBits(asuint(p.radiance.x)*PROBE_RAYS+job.y^0x4c10f72du)};
    PhaseSampler stream=(PhaseSampler)0;
    uint base=encodePhase(probePhase(cam,p,job.x,grid,pc.noise));
    stream.initial(base,guide.target(base),0);
    uint extra=encodePhase(seq.sobol(1));
    stream.initial(extra,guide.target(extra),seq.random(2));
    ReuseBudget budget={2,1};
    [unroll]for(uint k=0;k<2;k++) {
        if(sources[k]!=~0u) {
            PhaseHistory old=((PhaseHistory*)pc.previous)[sources[k]*PROBE_RAYS+job.y];
            if(old.recent(frame))
                stream.reuse(old,guide.target(old.phase),budget,k==0,seq.random(3+k));
        }
        if(k==0)((PhaseHistory*)pc.current)[slot]=stream.history(frame);
    }
    outPhase[index]=uint2(stream.state.selected,asuint(stream.state.normalization()));
    recordResampling(cam,FB_RESAMPLE_GI,stream.counters);
}
