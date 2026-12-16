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
    uint4 guide;       // packed depth/tag, normal/lights, seed pixel, material revision
    DirectionBin bins[PROBE_BINS];
};
DirectionTile* directionTiles(uint64_t data) { return (DirectionTile*)(data+16); }

float2 probePhase(GpuCamera cam,uint index,uint2 grid,uint noise) {
    uint tile=index>>1u;
    uint2 xy=uint2(tile%grid.x,tile/grid.x);
    return blueSample(noise,xy+(index&1u)*uint2(13u,19u),cam.screen_and_counts.w);
}
float3 probeRay(uint cell,uint child,float2 phase) {
    if(child!=0)phase=(phase+float2(quadrant(child-1u)))*0.5;
    return screenLayout.jittered(cell,phase);
}
// Units of the base cell solid angle, 4*pi/64. The ranking PDF selects
// subdivisions. It does not multiply radiance a second time.
float cellArea(uint child) {return child==0?1.0:0.25;}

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
    DirectionBin bin;
    bin.color=packRadiance(value.rgb);
    bin.distribution=packPair(float2(value.w,distance));
    bin.support=packPair(float2(area,age));
    return bin;
}
#endif
