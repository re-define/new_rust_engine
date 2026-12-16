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

struct LightCell {
    float3 p;
    uint normal, receiver, flags;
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
    a.weight=c.lights.weight;
    return a;
}
LightCell decodePacket(LightPacket a) {
    LightCell c;
    c.p=a.p;
    c.normal=a.normal;
    c.receiver=a.receiver;
    c.flags=a.ids.x>>24;
    c.lights.id=uint4(a.ids.x,a.ids.x>>12,a.ids.y,a.ids.y>>12)&4095u;
    c.lights.weight=a.weight;
    return c;
}
