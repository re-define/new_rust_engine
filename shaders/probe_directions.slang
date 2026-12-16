#ifndef PROBE_DIRECTIONS_INCLUDED
#define PROBE_DIRECTIONS_INCLUDED

// Find up to four previous tiles supporting this receiver. The same
// correspondence guides the next PDF and verifies later measurements.
struct ProbeHistory {
    uint4 slots;
    float4 weights;
    uint lights;
    float motion;
    float confidence;
    uint covered;
};

// Linear, buffer-backed octahedral texture. Coordinates within a tile
// always denote world directions, independent of the receiver normal.
struct DirectionBin {
    uint color;        // RGB9E5, scene linear
    uint distribution; // luminance second moment and signed hit distance
    uint support;      // projected area and signed age (negative for occlusion change)
};
struct DirectionTile {
    uint4 guide;       // depth/tag/state, normal/lights, seed pixel, material revision
    DirectionBin bins[PROBE_RAYS];
};
// Age belongs to individual bins. In the tile guide, bit 27 marks a
// valid receiver and bit 28 marks at least one moving ray out of <=64.
static const uint PROBE_MOVING=1u<<28;
DirectionTile* directionTiles(uint64_t data) {
    static_assert(sizeof(DirectionTile)==STRIDE_DIRECTION_TILE, "DirectionTile stride differs from host allocation");
    return (DirectionTile*)(data+16);
}

uint2* historyMap(uint64_t data,uint2 grid) {
    return (uint2*)(directionTiles(data)+probeCapacity(grid));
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

float varianceGI(float4 signal) {
    float l=lightLuma(signal.rgb);
    return max(0,signal.w-l*l);
}
float4 binValue(DirectionBin bin) {
    return float4(unpackRadiance(bin.color),unpackPair(bin.distribution).x);
}
float hitDistance(DirectionBin bin) {return unpackPair(bin.distribution).y;}
float binArea(DirectionBin bin) {return unpackPair(bin.support).x;}
DirectionBin encodeBin(float4 value,float distance,float area,float age) {
    static_assert(sizeof(DirectionBin)==STRIDE_DIRECTION_BIN, "DirectionBin stride differs from host allocation");
    DirectionBin bin;
    bin.color=packRadiance(value.rgb);
    bin.distribution=packPair(float2(value.w,distance));
    bin.support=packPair(float2(area,age));
    return bin;
}
#endif
