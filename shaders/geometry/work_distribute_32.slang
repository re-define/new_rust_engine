#ifndef WORK_DISTRIBUTE_32_INCLUDED
#define WORK_DISTRIBUTE_32_INCLUDED

// Portable 32-thread Hillis-Steele LDS work distributor (wave-size agnostic across Wave16/32/64).
// Shared by `cluster_tess_rast.slang` (Immediate Dice + ClusterSplit) and `tess_patch_split.slang`.
groupshared uint sWorkAccum[32];
groupshared uint sWorkSource[32];
groupshared uint sWorkBoundary[32];

/// Inclusive prefix sum + active-producer compaction over 32 lanes (2-barrier Wave32 fast path,
/// portable Hillis-Steele fallback on other wave sizes).
uint prepareDistribution32(uint lane, uint num_items, out uint out_active_producers) {
    if (WaveGetLaneCount() == 32u) {
        uint my_accum = WavePrefixSum(num_items) + num_items;
        uint work_tail = WaveActiveSum(num_items);
        bool has_work = num_items > 0u;
        uint compact_idx = WavePrefixCountBits(has_work);
        out_active_producers = WaveActiveCountBits(has_work);

        sWorkSource[lane] = 0u;
        sWorkAccum[lane] = work_tail + 32u;
        GroupMemoryBarrierWithGroupSync();
        if (has_work) {
            sWorkSource[compact_idx] = lane;
            sWorkAccum[compact_idx] = my_accum;
        }
        GroupMemoryBarrierWithGroupSync();
        return work_tail;
    }

    sWorkAccum[lane] = num_items;
    sWorkBoundary[lane] = (num_items > 0u) ? 1u : 0u;
    GroupMemoryBarrierWithGroupSync();

    [unroll]
    for (uint stride = 1u; stride < 32u; stride <<= 1u) {
        uint va = (lane >= stride) ? sWorkAccum[lane - stride] : 0u;
        uint vb = (lane >= stride) ? sWorkBoundary[lane - stride] : 0u;
        GroupMemoryBarrierWithGroupSync();
        sWorkAccum[lane] += va;
        sWorkBoundary[lane] += vb;
        GroupMemoryBarrierWithGroupSync();
    }

    uint work_tail = sWorkAccum[31];
    out_active_producers = sWorkBoundary[31];
    uint my_accum = sWorkAccum[lane];
    uint compact_idx = sWorkBoundary[lane] - 1u;
    GroupMemoryBarrierWithGroupSync();

    // Compact active producers into dense prefix `[0 .. active_producers)`.
    sWorkSource[lane] = 0u;
    sWorkAccum[lane] = work_tail + 32u;
    GroupMemoryBarrierWithGroupSync();

    if (num_items > 0u) {
        sWorkSource[compact_idx] = lane;
        sWorkAccum[compact_idx] = my_accum;
    }
    GroupMemoryBarrierWithGroupSync();
    return work_tail;
}

/// Exclusive prefix sum of binary boundary markers in `sWorkBoundary` (0-barrier Wave32 fast path!).
uint prefixSumBoundary32(uint lane, out uint out_total) {
    uint my_flag = sWorkBoundary[lane];
    if (WaveGetLaneCount() == 32u) {
        bool marked = my_flag != 0u;
        out_total = WaveActiveCountBits(marked);
        return WavePrefixCountBits(marked);
    }
    GroupMemoryBarrierWithGroupSync();
    [unroll]
    for (uint stride = 1u; stride < 32u; stride <<= 1u) {
        uint v = (lane >= stride) ? sWorkBoundary[lane - stride] : 0u;
        GroupMemoryBarrierWithGroupSync();
        sWorkBoundary[lane] += v;
        GroupMemoryBarrierWithGroupSync();
    }
    out_total = sWorkBoundary[31];
    return sWorkBoundary[lane] - my_flag;
}

/// Resolve producer lane and local item index for one uniform 32-lane work slice `[work_head .. work_head + 32)`.
/// Must be called uniformly by all 32 lanes of the workgroup.
bool beginWorkSlice32(
    uint lane,
    uint work_head,
    uint work_tail,
    uint producers,
    uint src_head,
    out uint out_src_lane,
    out uint out_local_item,
    out uint out_boundary_count
) {
    sWorkBoundary[lane] = 0u;
    GroupMemoryBarrierWithGroupSync();

    if (lane < producers) {
        uint acc = sWorkAccum[lane];
        if (acc > work_head) {
            uint last_item = acc - work_head - 1u;
            if (last_item < 32u) {
                sWorkBoundary[last_item] = 1u;
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    uint prefix = prefixSumBoundary32(lane, out_boundary_count);
    bool active = (work_head + lane) < work_tail;
    uint q_idx = active ? min(src_head + prefix, producers - 1u) : 0u;
    out_src_lane = sWorkSource[q_idx];
    uint first_item = (q_idx > 0u) ? sWorkAccum[q_idx - 1u] : 0u;
    out_local_item = active ? (work_head + lane - first_item) : 0u;
    return active;
}

#endif
