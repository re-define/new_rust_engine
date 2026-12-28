#ifndef LIGHT_PACKET_INCLUDED
#define LIGHT_PACKET_INCLUDED
#include "lighting/direct/light_proposal.slang"

// Rotate the checkerboard over all four representatives in four frames.
uint2 lightRepresentative(uint2 cell,uint2 size,uint frame) {
    uint phase=(cell.x&1u)+2*cell.y+frame;
    return min(cell*2+uint2((phase>>1)&1u,1u-(phase&1u)),size-1);
}

// A fixed screen address lets stochastic upsampling cross group borders.
// The compact work list contains addresses, never a second copy of a packet.
struct LightPacket {
    float3 p;
    uint normal;
    uint2 ids;
    float4 weight;
};
LightPacket encodePacket(float3 p,float3 normal,SelectedLights selected) {
    static_assert(sizeof(LightPacket)==STRIDE_LIGHT_PACKET,"MegaLights packet layout");
    LightPacket packet;
    packet.p=p;
    packet.normal=packDirection16(normal);
    packet.ids=selected.sample.xz|(selected.sample.yw<<16);
    packet.weight=selected.weight;
    return packet;
}
SelectedLights decodePacket(LightPacket packet) {
    SelectedLights result;
    result.sample=uint4(packet.ids.x,packet.ids.x>>16,packet.ids.y,packet.ids.y>>16)&65535u;
    result.weight=packet.weight;
    return result;
}
float upsampleWeight(float2 offset,float planeError,float normalDot) {
    float normal=1-saturate(acos(saturate(normalDot))*(1.8/3.14159265));
    float2 tent=max(0,2-abs(offset));
    return tent.x*tent.y*exp2(-5000*planeError*planeError)*normal*normal;
}
uint selectBilinear(float4 weights,float u) {
    float value=u*dot(weights,1.0);
    if(weights.x>0 && value<=weights.x)return 0;
    if(weights.y>0 && value<=weights.x+weights.y)return 1;
    if(weights.z>0 && value<=weights.x+weights.y+weights.z)return 2;
    return 3;
}
#endif
