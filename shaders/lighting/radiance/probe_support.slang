#include "sampling/probes.slang"
#include "sampling/dispatch_queue.slang"

// Single seed layout from placement through resolve. Never use a material
// signature as a GI interpolation weight: adjacent meshes can share a plane.
struct Probe {
    float3 position;
    float depth;
    float3 normal;
    uint pixel;
    uint firstRay;
    uint flagsAndSpeed;
    // GiScheduleRays publishes the full precision blue-noise phase to all rays.
    // Only after scatter and filtering does integration reuse it for
    // inverse hit distance and moving fraction, consumed by Gi12Resolve.
    float2 phaseOrGuide;
};
static const uint PROBE_FOLIAGE=1u;
static const uint PROBE_YOUNG=2u;
static const uint PROBE_HAS_FAR=4u;
// Low half: three flags, then the covered clipmap level. High half: speed.
uint coveredProbeFlags(uint level) {
    static_assert(RC_LEVELS<=16u, "Probe far level must fit in four bits");
    return PROBE_HAS_FAR | (level<<3u);
}
uint coveredProbeLevel(Probe p) { return (p.flagsAndSpeed>>3u)&15u; }
bool foliageProbe(Probe p) { return (p.flagsAndSpeed&PROBE_FOLIAGE)!=0; }

uint2 seedPixel(Probe p,uint width) {
    static_assert(sizeof(Probe)==STRIDE_PROBE, "Probe stride differs from host allocation");
    return uint2(p.pixel%width,p.pixel/width);
}
uint2 probeGrid(uint2 size) { return (size+PROBE_SPACING-1u)/PROBE_SPACING; }
uint uniformCount(uint2 grid) { return grid.x*grid.y; }
uint probeCapacity(uint2 grid) {
    uint n=uniformCount(grid);
    return n+n/2;
}
static const uint PROBE_RAYS=PROBE_TRACE_SIDE*PROBE_TRACE_SIDE;
static const uint ADAPTIVE_TRIALS=8;
static const float MIN_PROBE_WEIGHT=0.01;

// One group allocates consecutive adaptive probes for eight tiles. The
// directory stores first index and count, followed by one allocation head.
uint2* adaptiveMap(uint64_t data,uint2 grid) {
    return (uint2*)((Probe*)data+probeCapacity(grid));
}
uint* adaptiveHead(uint64_t data,uint2 grid) {
    return (uint*)(adaptiveMap(data,grid)+uniformCount(grid));
}

uint2 quadrant(uint i) {return uint2(i&1u,(i>>1u)&1u);}
uint2 probeJitter(uint frame) {
    uint i=reversebits(frame&7u)>>29u;
    return uint2(i,(3*i)&7u)*PROBE_SPACING/8u;
}
struct ProbeFootprint {
    uint2 base;
    float2 fraction;

    uint tile(uint corner,uint2 grid) {
        uint2 q=min(base+quadrant(corner),grid-1);
        return q.y*grid.x+q.x;
    }
    float weight(uint corner) {
        float2 w=1-abs(fraction-float2(quadrant(corner)));
        return w.x*w.y;
    }
};
ProbeFootprint probeFootprint(float2 pixel,uint2 grid,uint frame) {
    // Expand the tent by one pixel on both sides. Clamp explicitly at
    // partial tiles and for views smaller than a whole 2x2 footprint.
    uint2 xy=uint2(max(0.,pixel-float2(probeJitter(frame))));
    ProbeFootprint q;
    q.base=min(xy/PROBE_SPACING,max(grid,2u)-2u);
    q.fraction=saturate(float2(xy-q.base*PROBE_SPACING+1u)/float(PROBE_SPACING+2u));
    return q;
}

float planeErrorSquared(float3 delta,float3 normal,float depth) {
    float error=dot(delta,normal)/max(depth,1.e-5);
    return error*error;
}
// x tests whether the primary signal is supported. y is only used when
// all four primary weights combined fail. Both use the receiver plane.
float2 planeWeights(float3 pos,float3 n,float depth,bool foliage,Probe candidate) {
    if(candidate.depth<=0)return 0;
    float relative=planeErrorSquared(candidate.position-pos,n,depth);
    return exp2(float2(foliage?-2500.:-10000.,-1000.)*relative);
}
// Receiver-plane support augmented with a relative-depth gate for foliage:
// curled leaves often have grazing normals where plane distance alone fails
// to reject background wall/sign probes seen through canopy gaps.
float2 probeSupportWeights(float3 pos,float3 n,float depth,bool foliage,Probe candidate) {
    float2 w=planeWeights(pos,n,depth,foliage,candidate);
    if(foliage && candidate.depth>0) {
        float relZ=(candidate.depth-depth)/max(depth,1.0);
        w*=exp2(-1200.0*relZ*relZ);
    }
    return w;
}
float adaptiveTent(float2 xy,Probe p,uint width) {
    float2 w=saturate(1.-abs(float2(seedPixel(p,width))-xy)/PROBE_SPACING);
    return w.x*w.y;
}
uint chooseProbe(float4 weights,float random) {
    float x=min(random,asfloat(0x3f7fffffu))*dot(weights,1.);
    return x<weights.x?0u:x<weights.x+weights.y?1u:x<weights.x+weights.y+weights.z?2u:3u;
}

// Every traced group corresponds to one probe. All children retain their
// parent direction so scatter does not depend on allocation order.
uint rayJob(uint probe,uint cell,uint child) {
    return (probe<<9)|(cell<<3)|child;
}
uint3 decodeJob(uint word) { return uint3(word>>9,(word>>3)&63u,word&7u); }
static const ProbeLayout screenLayout={PROBE_TRACE_SIDE,2*PROBE_TRACE_SIDE};
