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
static const uint PROBE_FOLIAGE=1u<<8;
static const uint PROBE_YOUNG=1u<<9;
bool foliageProbe(Probe p) { return (asuint(p.radiance.z)&PROBE_FOLIAGE)!=0; }
float probeSpeed(Probe p) { return unpackPair(asuint(p.radiance.z)).y; }

DirectionTile* directionTiles(uint64_t data) {
    static_assert(sizeof(DirectionTile)==STRIDE_DIRECTION_TILE, "DirectionTile stride differs from host allocation");
    return (DirectionTile*)(data+16);
}

// Assignment rank may change when an unrelated tile needs an extra seed.
// Keep the phase tied to its actual screen footprint, never the pool offset.
float2 probePhase(GpuCamera cam,Probe p,uint index,uint2 grid,uint noise) {
    uint2 px=seedPixel(p,cam.screen_and_counts.x);
    uint2 xy=px/PROBE_SPACING;
    if(index>=uniformCount(grid))xy+=uint2(13,19)+(px%PROBE_SPACING);
    return blueSample(noise,xy,cam.screen_and_counts.w);
}
float3 probeRay(uint cell,uint child,float2 phase) {
    if(child==0)return screenLayout.jitteredBase(cell,phase);
    return screenLayout.jittered(screenLayout.child(cell,child-1u),phase);
}
// Units of the base cell solid angle, 4*pi/64. The ranking PDF selects
// subdivisions. It does not multiply radiance a second time.
float cellArea(uint child) {return child==0?1.0:0.25;}

// Reproject the nearer of two endpoints to preserve contact lighting.
// Use the sine of the angular error over the small (10 degree) filter cone.
float probeHitAgreement(float3 axis,float3 delta,float center,float other,bool relaxed=false) {
    if((center<0)!=(other<0))return 0;
    if(relaxed)return 1;
    float3 endpoint=delta+axis*min(abs(center),abs(other));
    float axial=dot(endpoint,axis);
    if(axial<=0)return 0;
    float3 lateral=endpoint-axial*axis;
    float error=dot(lateral,lateral)/max(1.e-10,dot(endpoint,endpoint));
    return saturate(1-sqrt(error)*5.7587705);
}

float3 binValue(DirectionBin bin) { return unpackRadiance(bin.color); }
float hitDistance(DirectionBin bin) { return unpackPair(bin.geometry).x; }
float binArea(DirectionBin bin) { return float((bin.geometry>>16)&7u)*0.25; }
float movingArea(DirectionBin bin) { return float((bin.geometry>>19)&7u)*0.25; }
DirectionBin encodeBin(float3 value,float distance,float area,float moving) {
    static_assert(sizeof(DirectionBin)==STRIDE_DIRECTION_BIN,"Directional bin layout");
    DirectionBin bin;
    uint2 flags=uint2(round(4.*saturate(float2(area,moving))));
    bin.color=packRadiance(value);
    bin.geometry=packPair(float2(clamp(distance,0,65504),0))|(flags.x<<16)|(flags.y<<19);
    return bin;
}
#endif
