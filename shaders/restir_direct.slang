import common;
#include "bsdf.slang"
#include "sampling/resampling.slang"
#include "sampling/validation.slang"
#include "sampling/dispatch_queue.slang"
#include "sampling/metrics.slang"
#include "light_proposal.slang"
#include "light_packet.slang"
#include "light_screen_guide.slang"

struct LightResamplePush {
    uint64_t camera, packets, queue, previous, current, guide, masks;
    uint gbuf, ltc, motion, stride, noise, pad;
};
[[vk::push_constant]] ConstantBuffer<LightResamplePush> pc;
#include "direct_receiver.slang"

// Sampling domain = the contributing light set minus the exact anchor.
// Each owner stores only its temporal winner. Spatial feedback never
// recirculates and all visibility is measured in the next GPU pass.
struct DiHistory {
    uint2 guide;
    uint frame,support;
    uint lamp,key;
    ResamplingWeight weight;
};

bool readCandidate(GpuCamera cam,HistoryPlane plane,int2 tap,uint support,out DiHistory h) {
    h=(DiHistory)0;
    uint2 size=cam.screen_and_counts.xy;
    if(any(uint2(tap)>=size))return false;
    h=((DiHistory*)pc.previous)[tap.x+size.x*tap.y];
    if(h.frame+1!=cam.screen_and_counts.w || h.support!=support ||
       h.lamp>=cam.screen_and_counts.z || h.weight.count<=0 ||
       compatible(plane,h.guide,tap)<0.8)return false;
    return h.key==lightKey(((GpuLight*)cam.primaryLights)[h.lamp]);
}
bool previousOwner(GpuCamera cam,HistoryPlane plane,int2 tap,uint support,out DiHistory h) {
    if(readCandidate(cam,plane,tap,support,h))return true;
    uint2 size=cam.screen_and_counts.xy;
    if(pc.stride==1 || any(uint2(tap)>=size))return false;
    uint2 block=uint2(tap)/2;
    float2 phase=shiftedRanks(blueRanks(pc.noise,block).zw,cam.screen_and_counts.w-1);
    uint2 owner=min(block*2+uint2(phase*2),size-1);
    return readCandidate(cam,plane,int2(owner),support,h);
}
uint tailSlot(uint index,uint anchor) {
    return index+uint(anchor!=0 && index+1>=anchor);
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_main(uint3 tid:SV_DispatchThreadID) {
    uint index=linearThread64(tid);
    if(index>=((uint*)pc.queue)[3])return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 size=cam.screen_and_counts.xy;
    LightPacket* packets=lightPackets(pc.packets,size);
    LightPacket a=packets[index];
    LightCell c=decodePacket(a);
    if((c.flags&CELL_RANDOM)==0)return;
    uint support=((uint*)pc.masks)[index];
    uint2 px=uint2(a.pixel%size.x,a.pixel/size.x);
    uint64_t vis=(*(GpuVisFrameDesc*)cam.vis_frame_bda).vis64_bda;
    DirectReceiver s;
    if(!loadReceiver(cam,vis,px,s))return;
    uint frame=cam.screen_and_counts.w;
    float4 motion=gTextures[pc.motion].Load(int3(px,0));
    uint revision=mixBits(cam.surfaceEpoch)>>18;
    HistoryPlane plane=previousPlane(cam,motion,px,s.n,revision);
    bool valid=pc.previous!=0 && canReproject(cam,plane);
    SampleSequence seq={frame,mixBits(a.pixel^0x8d17a5d3u)};
    uint count=(c.flags&CELL_COUNT)-uint(c.anchor!=0);
    // Random permutation gives each tail slot the full proposal marginal,
    // even when one of the CDF strata was replaced by the anchor.
    // Hash the slot dimension independently of the CDF's blue-noise
    // phase. A second XOR shift of the same Sobol bits would correlate.
    uint shift=uint(seq.random(0)*count);
    float angle=seq.sobol(0).y*6.283185307;
    float2 axis=float2(cos(angle),sin(angle));
    VisibilityGuide guide=readGuide(cam,pc.guide,(float2(px)+0.5)/size,motion,c.receiver);
    // A rejected receiver stamp means that last frame's visibility-guided
    // tail may drastically under-sample a newly revealed group of lights.
    // Keep the new CDF intact for one frame, but still seed the next history.
    if(pc.guide!=0 && c.receiver!=0 && !any(guide.tested))valid=false;
    // Never replace an anchor or reuse the same tail slot twice. Preserve
    // the negative correlation of other stratified samples.
    uint resampled=min(2u,count);
    uint4 stats=uint4(resampled,0,0,0);
    ReuseBudget budget={2,1};
    GpuLight* lights=(GpuLight*)cam.primaryLights;
    [loop]for(uint k=0;k<resampled;k++) {
        uint dst=tailSlot((k+shift)%count,c.anchor);
        uint id=c.lights.id[dst];
        float importance=logImportance(combined(localResponse(lights[id],s)));
        importance*=guideWeight(guide,lightKey(lights[id]));
        float inversePdf=c.lights.weight[dst]*count;
        Reservoir<uint> r=(Reservoir<uint>)0;
        r.initialRIS(id,importance,1/inversePdf,0);
        if(!r.valid())continue;
        if(valid) {
            int2 tap=int2(round(plane.pixel));
            if(k!=0) {
                tap+=int2(round(axis*(2.0+2.0*seq.random(8+k))));
            }
            DiHistory h;
            if(previousOwner(cam,plane,tap,support,h)) {
                float target=logImportance(combined(localResponse(lights[h.lamp],s)));
                target*=guideWeight(guide,h.key);
                float u=seq.random(1+k);
                if(target>0 && isfinite(target)) {
                    if(k==0) {
                        stats.y++;
                        stats.w+=uint(temporalResampling(r,h.lamp,h.weight,target,1,budget,u));
                    } else {
                        stats.z++;
                        stats.w+=uint(spatialResampling(r,h.lamp,h.weight,target,1,budget,u));
                    }
                }
            }
        }
        ResamplingWeight weight=exportWeight(r);
        if(!isfinite(weight.normalization) || weight.normalization<=0)continue;
        c.lights.id[dst]=r.selected;
        c.lights.weight[dst]=weight.normalization/count;
        if(k==0) {
            float z=-mul(cam.view,float4(s.p,1)).z;
            uint2 guide=uint2(packGuide(z,motion.w,1),historyNormal(s.n,revision));
            DiHistory next={guide,frame,support,r.selected,lightKey(lights[r.selected]),weight};
            ((DiHistory*)pc.current)[a.pixel]=next;
        }
    }
    packets[index]=encodePacket(c,a.pixel);
    recordResampling(cam,FB_RESAMPLE_DIRECT,stats);
}
