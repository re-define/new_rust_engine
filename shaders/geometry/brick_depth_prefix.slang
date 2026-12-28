// Official UE `NaniteRasterBinning.usf::RasterGroupDepthBlock` Exclusive Prefix Sum!
// (`brick_depth_prefix.slang`)
// Dispatched with 2 workgroups of 64 threads (`groupID.x = 0` for SW bricks, `1` for HW bricks):
// transforms per-bucket counts `depth_buckets[block + 0..63]` into Front-to-Back exclusive offsets
// (`bucket 0` = nearest to camera -> `bucket 63` = farthest) in ONE 64-thread workgroup!
import core.common;

struct DepthPrefixPush {
    uint64_t depth_buckets_bda; // uint[256]: 4 blocks × 64 buckets
    uint base_block;            // 0 = Pass 1 (blocks 0,1), 2 = Pass 2 (blocks 2,3)
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<DepthPrefixPush> pc;

// Single-barrier subgroup exclusive prefix sum over 64 Front-to-Back depth buckets
// (replaces 12-barrier Blelloch LDS scan; works across Wave8/16/32/64 GPUs!).
groupshared uint s_wave[8];

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint block = pc.base_block + groupID.x;
    uint base = block * DEPTH_BUCKET_COUNT;
    uint tid = gtid.x;
    uint* buckets = (uint*)pc.depth_buckets_bda;

    uint val = buckets[base + tid];
    uint excl = WavePrefixSum(val);
    uint wave_size = WaveGetLaneCount();
    uint wave_idx = tid / wave_size;
    if (WaveGetLaneIndex() == wave_size - 1u) {
        s_wave[wave_idx] = excl + val;
    }
    GroupMemoryBarrierWithGroupSync();

    uint carry = 0u;
    for (uint w = 0u; w < wave_idx; ++w) {
        carry += s_wave[w];
    }
    buckets[base + tid] = excl + carry;
}
