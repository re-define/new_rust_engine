struct RcPush {
    uint64_t camera, data, work, probes, cache, feedback, vis, tlas, bindings, skySh;
    uint direct,normal,albedo,motion,probeCount,pad;
};
[[vk::push_constant]] ConstantBuffer<RcPush> pc;

// 0..2 dispatch, 3 reset, 4..6 budget, 8..23 priority histogram.
// Each marked directory slot holds a priority+1 until compaction.
uint* rcDemand() {return (uint*)pc.work+32;}
uint* rcQueue() {return rcDemand()+RC_COUNT;}
