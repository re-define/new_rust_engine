#include "sampling/probes.slang"
#include "sampling/dispatch_queue.slang"

// position.w is a surface signature. normal.w is positive view depth.
// The last 16 bytes hold seed metadata until final irradiance integration.
struct Probe {
    float4 position, normal, radiance;
};
float probeWidth(GpuCamera cam,float z) {
    static_assert(sizeof(Probe)==STRIDE_PROBE, "Probe stride differs from host allocation");
    return max(0.003,2.0*PROBE_SPACING*z/(abs(cam.proj[1][1])*cam.screen_and_counts.y));
}

// Placement and reconstruction share the same support thresholds.
static const float PROBE_PRIMARY_MIN=0.005;
static const float PROBE_FALLBACK_MIN=0.01;
float screenSupport(float2 delta) {return exp2(-1.6*dot(delta,delta));}

// Measure coverage in projected probe spacings. Plane error in both
// directions prevents a grazing face supporting the surface behind it.
float surfaceWeight(float3 pos,float3 n,float tag,float width,Probe p) {
    if(tag!=p.position.w || p.normal.w<=0)return 0;
    float3 d=p.position.xyz-pos;
    float plane=max(abs(dot(d,n)),abs(dot(d,p.normal.xyz)));
    float cosine=saturate(dot(n,p.normal.xyz));
    float attenuation=(2.5*plane+0.20*length(d))/width;
    return cosine*cosine*cosine*exp2(-attenuation);
}
float seedSupport(Probe test,Probe sample,float spacing) {
    return surfaceWeight(test.position.xyz,test.normal.xyz,test.position.w,spacing,sample);
}
bool redundantSeed(Probe current,Probe neighbor,float spacing,float2 delta) {
    return dot(delta,delta)<0.95 && seedSupport(current,neighbor,spacing)>0.68;
}

// Secondary support for disjoint pieces of one receiver. Bound
// extrapolation on both sides of a crease. Parallel, separated layers
// retain the stricter metric plane gate even far from the camera.
float probeFallback(float3 p,float3 n,float depth,float width,Probe tap) {
    if(tap.normal.w<=0)return 0;
    float cosine=dot(n,tap.normal.xyz);
    float3 delta=tap.position.xyz-p;
    float d2=dot(delta,delta)/(width*width);
    if(cosine<0.45 || d2>6.25)return 0;
    float a=abs(dot(delta,n)),b=abs(dot(delta,tap.normal.xyz));
    float plane=max(a,b);
    if(cosine>0.98 && plane>0.035)return 0;
    if(plane>0.65*width+0.012)return 0;
    float error=plane/max(0.001,depth);
    float w=saturate((cosine-0.45)/0.50)*saturate(1-d2/6.25);
    return w*exp2(-1000*error*error);
}

uint2 probeGrid(uint2 size) { return (size+PROBE_SPACING-1u)/PROBE_SPACING; }
static const uint PROBE_RAYS=PROBE_TRACE_SIDE*PROBE_TRACE_SIDE;

// All 64 lanes of an indirect workgroup refer to one probe. Keep the
// parent cell on split jobs so reduction never depends on queue ordering.
uint rayJob(uint probe,uint cell,uint child) {
    return (probe<<9)|(cell<<3)|child;
}
uint3 decodeJob(uint word) { return uint3(word>>9,(word>>3)&63u,word&7u); }
uint2 quadrant(uint i) {return uint2(i&1u,(i>>1u)&1u);}
// Each base cell owns one persistent direction and up to four observations.
static const ProbeLayout screenLayout={PROBE_TRACE_SIDE,2*PROBE_TRACE_SIDE};

uint2 seedPixel(Probe p,uint width) {
    uint i=asuint(p.radiance.x);
    return uint2(i%width,i/width);
}
// The uniforms precede a half-resolution pool. The trailing tile directory
// contains two absolute additional probe indices (or INVALID_PROBE).
static const uint INVALID_PROBE=0xffffffffu;
uint uniformCount(uint2 grid) {return grid.x*grid.y;}
uint probeCapacity(uint2 grid) {
    uint n=uniformCount(grid);
    return n+(n+1u)/2u;
}
uint2* adaptiveMap(uint64_t data,uint2 grid) {
    return (uint2*)((Probe*)data+probeCapacity(grid));
}
// Blocks are packed in row-major order even at the right and bottom edges.
// All preceding blocks have even area. Only the last may round up.
uint2 adaptiveBlock(uint2 origin,uint2 grid) {
    uint2 extent=min(grid-origin,8u);
    uint start=(origin.y*grid.x+origin.x*extent.y)/2u;
    return uint2(uniformCount(grid)+start,(extent.x*extent.y+1u)/2u);
}
