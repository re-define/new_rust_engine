struct RcPush {
    uint64_t camera, data, work, probes, cache, feedback, vis, tlas, bindings, skySh;
    uint64_t exitance, brdf, tiles, scratch;
    uint gbuf,motion,probeCount,_pad;
};
[[vk::push_constant]] ConstantBuffer<RcPush> pc;

// The first indirect dispatch counts updated probes. The second counts
// 8x8 ray tiles. Neither command needs a CPU readback or an upper-bound launch.
static const uint RC_JOB_MASK=0x00ffffffu;
static const uint RC_FULL_RATE=0x80000000u;
static const uint RC_PDF_WORDS=10;
uint* rcControl() {return (uint*)pc.work;}
uint* rcDemand() {return rcControl()+RC_CONTROL_WORDS;}
uint* rcQueue() {return rcDemand()+RC_COUNT;}
uint* rcBrdf(uint job) {return rcQueue()+RC_MAX_UPDATES+job*RC_PDF_WORDS;}
uint* rcTiles() {return (uint*)pc.tiles;}
RcRay* rcRaw(uint job) {return (RcRay*)pc.scratch+job*RC_RAYS;}
RcRay* rcFiltered(uint job) {return rcRaw(RC_MAX_UPDATES+job);}

// Four bits in the top byte of a scheduled job describe the resolution of each
// parent tile. The sign bit before tile generation requests full rate.
uint rcJobSlot(uint job) {return rcQueue()[job]&RC_JOB_MASK;}
uint rcJobMask(uint job) {return rcQueue()[job]>>24;}
