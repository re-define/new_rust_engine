#include "effects/specular_path.slang"
#include "sampling/phase.slang"
#include "sampling/validation.slang"
#include "sampling/metrics.slang"

// Reuse a coordinate in a truncated glossy footprint. This does not
// reuse a world hit across different receivers. The same coordinate
// always maps through the *current* mirror axis and roughness.
struct GlossyCone {
    float3 mirror,p;
    float width,distance;
    float3 direction(uint packed) {
        float2 u=decodePhase(packed);
        float cdf=0.75*u.y;
        // Truncated GGX radial slope CDF. Its density is included in the
        // change of variables from uniform phase to glossy footprint.
        float2 disk=float2(u.x,cdf/(1-cdf));
        return normalize(mirror+width*diskDirection(mirror,disk));
    }
    float target(GpuCamera cam,uint packed) {
        if(distance<=0)return 1;
        float4 clip=mul(cam.view_proj,float4(p+direction(packed)*distance,1));
        if(clip.w<=0)return 1;
        float2 uv=clip.xy*(0.5/clip.w)+0.5;
        if(any(uv<0) || any(uv>=1))return 1;
        // Last distance predicts a *proposal*, never a hit. Keep positive
        // support even when the projection crosses a disocclusion.
        float power=lightingDensity(reflRadiance(uv));
        return 0.85+0.3*power/(0.5+power);
    }
};
bool previousPath(uint2 size,uint frame,HistoryPlane plane,int2 q,uint tag,out SpecularPath prior) {
    prior=(SpecularPath)0;
    if(any(uint2(q)>=size))return false;
    prior=((SpecularPath*)pc.previous)[q.x+size.x*q.y];
    return prior.temporal.recent(frame) && compatible(plane,prior.guide,q)>=0.92
        && abs(int(prior.guide.x>>27)-int(tag))<=2;
}

struct GlossySample {
    SpecularPath path;
    float3 direction;
    float weight;
};

GlossySample resampleGlossy(GpuCamera cam,uint2 px,uint index,float3 p,float3 n,float3 mirror,float rough) {
    uint2 size=cam.screen_and_counts.xy;
    uint frame=cam.screen_and_counts.w;
    uint revision=mixBits(cam.surfaceEpoch^cam.skyRevision)>>18;
    uint tag=1+uint(round(30*saturate(rough*2)));
    float4 motion=gTextures[reflMotion()].Load(int3(px,0));
    HistoryPlane plane=previousPlane(cam,motion,float2(px),n,revision);
    SampleSequence seq={frame,mixBits(index^0x817dfa3bu)};
    float2 axis=seq.sobol(0);
    int2 delta=int2(round(diskDirection(float3(0,0,1),float2(axis.x,0.25+0.75*axis.y)).xy*3));
    SpecularPath temporal=(SpecularPath)0,spatial=(SpecularPath)0;
    bool validT=false,validS=false;
    if(pc.previous!=0 && canReproject(cam,plane)) {
        int2 tap=int2(round(plane.pixel));
        validT=previousPath(size,frame,plane,tap,tag,temporal);
        validS=previousPath(size,frame,plane,tap+delta,tag,spatial);
    }
    float depth=-mul(cam.view,float4(p,1)).z;
    // The existing screen/RT cone already integrates the material width.
    // Sample at most half a projected pixel inside it. At CDF=.75 the
    // maximum slope is sqrt(3) and the projection scales by half-height.
    float pixel=0.577350269/(abs(cam.proj[1][1])*size.y);
    float spread=min(0.22*rough*rough,pixel)*smoothstep(0.20,0.32,rough);
    spread=min(spread,0.35*dot(n,mirror));
    GlossyCone cone={mirror,p,spread,validT?temporal.distance:0};
    PhaseSampler stream=(PhaseSampler)0;
    uint first=encodePhase(seq.sobol(1));
    uint second=encodePhase(seq.sobol(2));
    stream.initial(first,cone.target(cam,first),0);
    stream.initial(second,cone.target(cam,second),seq.random(3));
    ReuseBudget budget={2,1};
    if(validT)
        stream.reuse(temporal.temporal,cone.target(cam,temporal.temporal.phase),budget,true,seq.random(4));
    GlossySample sample;
    sample.path.temporal=stream.history(frame);
    if(validS)
        stream.reuse(spatial.temporal,cone.target(cam,spatial.temporal.phase),budget,false,seq.random(5));
    sample.direction=cone.direction(stream.state.selected);
    sample.weight=stream.state.normalization();
    sample.path.guide=uint2(packGuide(depth,motion.w,tag),historyNormal(n,revision));
    sample.path.ray=packDirection16(sample.direction);
    sample.path.distance=0;
    recordResampling(cam,FB_RESAMPLE_REFLECTION,stream.counters);
    return sample;
}
