// The index map stores a packet number or one of two sentinels. Empty
// cells and cheap analytic lights need no shadow packet at all.
static const uint NO_LIGHTS=0xffffffffu;
static const uint ANALYTIC_ONLY=0xfffffffeu;
static const uint CELL_COUNT=7u;
static const uint CELL_REPAIR=8u;
static const uint CELL_ANALYTIC=16u;
static const uint CELL_DENSE=32u;
static const uint CELL_RANDOM=64u;
static const uint CELL_NOISY=128u;

// The 2x2 representative and the previous-frame lookup must agree even
// at the last partially covered block of an odd-sized viewport.
uint2 lightRepresentative(uint noise,uint2 block,uint2 size,uint frame) {
    float2 u=shiftedRanks(fixedRanks(noise,block),frame);
    return min(2*block+uint2(2*u),size-1);
}

struct LightCell {
    float3 p;
    uint normal, receiver, flags, anchor, support;
    SelectedLights lights;
};

// 48 bytes. The grid uses <=12 bits per light index. Preserve full
// precision weights, including the sign of a measured shadow miss.
struct LightPacket {
    float3 p;
    uint normal;
    uint pixel,receiver;
    uint2 ids;
    float4 weight;
};
LightPacket encodePacket(LightCell c,uint pixel) {
    LightPacket a;
    a.p=c.p;
    a.normal=c.normal;
    a.pixel=pixel;
    a.receiver=c.receiver;
    a.ids=c.lights.id.xz|(c.lights.id.yw<<12);
    a.ids.x|=c.flags<<24;
    a.ids.y|=c.anchor<<24;
    a.weight=c.lights.weight;
    return a;
}
LightCell decodePacket(LightPacket a) {
    LightCell c;
    c.p=a.p;
    c.normal=a.normal;
    c.receiver=a.receiver;
    c.flags=a.ids.x>>24;
    c.anchor=a.ids.y>>24;
    c.support=0;
    c.lights.id=uint4(a.ids.x,a.ids.x>>12,a.ids.y,a.ids.y>>12)&4095u;
    c.lights.weight=a.weight;
    return c;
}

LightPacket* lightPackets(uint64_t address,uint2 size) {
    static_assert(sizeof(LightPacket)==STRIDE_LIGHT_PACKET, "LightPacket stride differs from host allocation");
    return (LightPacket*)(address+uint64_t(size.x)*size.y*4);
}
