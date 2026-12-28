#ifndef PROBE_DIRECTIONS_INCLUDED
#define PROBE_DIRECTIONS_INCLUDED

// Four previous uniform probes guide the next distribution. Samples
// themselves are traced again. No color history is accumulated per cone.
struct ProbeHistory {
    uint4 slots;
    float4 weights;
    float speed;
    uint covered;
};
// Each child covers exactly 1/4 of its parent. Two bytes keep hit depth,
// the remaining bits carry coverage and the moving fraction separately.
struct DirectionBin {
    uint color;
    uint geometry;
};
struct DirectionTile {
    uint4 guide;       // state + three camera-relative world coordinates
    DirectionBin bins[PROBE_RAYS];
};
static const uint PROBE_MOVING=1u<<28;
static const uint PROBE_DISOCCLUDED=1u<<29;
float probeSpeed(Probe p) { return unpackPair(p.flagsAndSpeed).y; }
DirectionTile* directionTiles(uint64_t data) {
    static_assert(sizeof(DirectionTile)==STRIDE_DIRECTION_TILE, "DirectionTile stride differs from host allocation");
    return (DirectionTile*)(data+16);
}

// The uniform seed and every adaptive receiver in the same jittered tile
// share a direction phase. Allocation order cannot change ray directions.
uint2 probeTile(GpuCamera cam,Probe p,uint2 grid) {
    int2 delta=int2(seedPixel(p,cam.screen_and_counts.x))-int2(probeJitter(cam.screen_and_counts.w));
    return min(uint2(max(0,delta+int(PROBE_SPACING/2)))/PROBE_SPACING,grid-1);
}
float2 probePhase(GpuCamera cam,Probe p,uint2 grid,uint noise) {
    return blueSample(noise,probeTile(cam,p,grid),cam.screen_and_counts.w&7u);
}
// Stochastic bilinear rounding in the plane of the equal-area map. Do
// not clamp outer edges: adjacent directions wrap across the folds.
uint scatterBin(uint cell,uint child,float2 phase,float2 dither) {
    float2 tx=float2(cell%PROBE_TRACE_SIDE,cell/PROBE_TRACE_SIDE);
    float2 within=child==0?phase:0.5*(float2(quadrant(child-1u))+phase);
    float2 uv=tx+within-0.5;
    int2 xy=int2(floor(uv))+int2(frac(uv)>=dither);
    return equalAreaNeighbor(xy,PROBE_TRACE_SIDE);
}
float3 probeRay(uint cell,uint child,float2 phase) {
    if(child==0)return screenLayout.jitteredBase(cell,phase);
    return screenLayout.jittered(screenLayout.child(cell,child-1u),phase);
}
// Units of the base cell solid angle, 4*pi/64. The ranking PDF selects
// subdivisions. It does not multiply radiance a second time.
float cellArea(uint child) {return child==0?1.0:0.25;}

// Reproject the nearer of two endpoints to preserve contact lighting.
// Reject an empty neighbor. A missing center can still gather measured rays.
float probeHitAgreement(float3 axis,float3 delta,float center,float other,bool relaxed=false) {
    if(other<0)return 0;
    if(relaxed)return 1;
    float3 point=delta+axis*(center>=0?min(center,other):other);
    float cosine=dot(point,axis)*rsqrt(max(1.e-10,dot(point,point)));
    return saturate(1-acos(saturate(cosine))*5.72957795);
}

float3 binValue(DirectionBin bin) { return unpackRadiance(bin.color); }
float hitDistance(DirectionBin bin) { return unpackPair(bin.geometry).x; }
float binArea(DirectionBin bin) { return float((bin.geometry>>16)&255u)*0.25; }
float movingArea(DirectionBin bin) { return float((bin.geometry>>24)&255u)*0.25; }
DirectionBin encodeBin(float3 value,float distance,float area,float moving) {
    static_assert(sizeof(DirectionBin)==STRIDE_DIRECTION_BIN,"Directional bin layout");
    DirectionBin bin;
    uint2 flags=uint2(min(255.,round(4.*float2(area,moving))));
    bin.color=packRadiance(value);
    bin.geometry=packPair(float2(clamp(distance,0,65504),0))|(flags.x<<16)|(flags.y<<24);
    return bin;
}
#endif
