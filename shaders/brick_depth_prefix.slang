// Official UE `NaniteRasterBinning.usf::RasterGroupDepthBlock` Exclusive Prefix Sum!
// (`brick_depth_prefix.slang`)
// Dispatched with 2 workgroups of 64 threads (`groupID.x = 0` for SW bricks, `1` for HW bricks):
// transforms per-bucket counts `depth_buckets[block + 0..63]` into Front-to-Back exclusive offsets
// (`bucket 0` = nearest to camera -> `bucket 63` = farthest) in ONE 64-thread workgroup!
import common;

struct DepthPrefixPush {
    uint64_t depth_buckets_bda; // uint[256]: 4 blocks × 64 buckets
    uint base_block;            // 0 = Pass 1 (blocks 0,1), 2 = Pass 2 (blocks 2,3)
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<DepthPrefixPush> pc;

groupshared uint s_scan[64];

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint block = pc.base_block + groupID.x;
    uint base = block * DEPTH_BUCKET_COUNT;
    uint tid = gtid.x;
    uint* buckets = (uint*)pc.depth_buckets_bda;

    s_scan[tid] = buckets[base + tid];
    GroupMemoryBarrierWithGroupSync();

    // Exact Blelloch up-sweep + down-sweep exclusive prefix sum over 64 buckets (`0..63` Front-to-Back!)
    [unroll]
    for (uint stride = 1u; stride < 64u; stride <<= 1u) {
        uint idx = (tid + 1u) * (stride << 1u) - 1u;
        if (idx < 64u) {
            s_scan[idx] += s_scan[idx - stride];
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (tid == 0u) {
        s_scan[63] = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    [unroll]
    for (uint stride = 32u; stride >= 1u; stride >>= 1u) {
        uint idx = (tid + 1u) * (stride << 1u) - 1u;
        if (idx < 64u) {
            uint t = s_scan[idx - stride];
            s_scan[idx - stride] = s_scan[idx];
            s_scan[idx] += t;
        }
        GroupMemoryBarrierWithGroupSync();
    }

    buckets[base + tid] = s_scan[tid];
}
