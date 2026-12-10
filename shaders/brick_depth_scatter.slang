// Official UE `NaniteRasterBinning.usf::RASTER_BIN_SCATTER` Front-to-Back Depth-Bucket Scatter!
// (`brick_depth_scatter.slang`)
// Reads unsorted brick jobs tagged with `(depth_bucket << 24)` in `job.z`, performs wave-scalarized
// allocation against prefix-summed `depth_buckets[block + bucket]`, strips the bucket tag, and writes
// strictly Front-to-Back sorted jobs into `out_sorted_bda` for maximum Early-Z rejection!
import common;

struct DepthScatterPush {
    uint64_t in_unsorted_bda;   // uint4[]
    uint64_t out_sorted_bda;    // uint4[]
    uint64_t depth_buckets_bda; // uint[256] (exclusive prefix-summed offsets!)
    uint64_t cluster_args_bda;  // uint[128]
    uint count_word_idx;        // 67/71 = SW Pass1/2, 85/89 = HW Pass1/2
    uint bucket_block;          // 0 = SW P1, 1 = HW P1, 2 = SW P2, 3 = HW P2
    uint max_items;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<DepthScatterPush> pc;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint total = min(((uint*)pc.cluster_args_bda)[pc.count_word_idx], pc.max_items);
    uint idx = tid.x;
    bool active = idx < total;

    uint4 job = uint4(0u, 0u, 0u, 0u);
    uint bucket = 0u;
    if (active) {
        job = ((uint4*)pc.in_unsorted_bda)[idx];
        bucket = min(job.z >> 24u, DEPTH_BUCKET_COUNT - 1u);
        job.z &= 0x00FFFFFFu;
    }

    uint* offsets = (uint*)pc.depth_buckets_bda;
    uint block_base = pc.bucket_block * DEPTH_BUCKET_COUNT;
    uint dst_slot = 0u;

    // UE Wave-Scalarized Scatter (`ScalarizeForEachMatching`): 1 atomic per unique depth bucket in wave!
    bool pending = active;
    while (WaveActiveAnyTrue(pending)) {
        if (pending) {
            uint u_bucket = WaveReadLaneFirst(bucket);
            if (bucket == u_bucket) {
                uint w_cnt = WaveActiveCountBits(true);
                uint w_off = WavePrefixCountBits(true);
                uint base = 0u;
                if (WaveIsFirstLane()) {
                    InterlockedAdd(offsets[block_base + u_bucket], w_cnt, base);
                }
                base = WaveReadLaneFirst(base);
                dst_slot = base + w_off;
                pending = false;
            }
        }
    }

    if (active && dst_slot < pc.max_items) {
        ((uint4*)pc.out_sorted_bda)[dst_slot] = job;
    }
}
