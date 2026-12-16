struct RcPush {
    uint64_t camera, data, work, probes, cache, feedback, vis, tlas, bindings, skySh;
    uint64_t exitance;
    uint gbuf,motion,probeCount,pad;
};
[[vk::push_constant]] ConstantBuffer<RcPush> pc;

// 0..2 dispatch, 3 reset, 4..6 budget, 7 allocation tickets,
// 8..23 priority histogram and 24 the free count after reclamation.
// Low 16 bits of demand are receiver lobes, high bits hold priority+1.
uint* rcDemand() {return (uint*)pc.work+32;}
uint* rcQueue() {return rcDemand()+RC_COUNT;}
