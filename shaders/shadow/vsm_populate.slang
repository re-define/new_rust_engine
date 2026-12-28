// Only dirty tiles participate. The original static depth remains available
// when dynamic casters move away or are removed.
import core.common;

struct VsmTilePush {
    uint64_t dirty_bda;
    uint64_t depth_bda;
    uint pool_slot;
    uint _pad;
};
[[vk::push_constant]] ConstantBuffer<VsmTilePush> pc;

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_clear(uint3 tid : SV_DispatchThreadID) {
    uint2 entry = ((uint2*)pc.dirty_bda)[tid.z];
    uint flags = entry.x >> 16u;
    uint index = vsmDepthIndex(entry.y, tid.xy);
    uint* depth = (uint*)pc.depth_bda;
    if ((flags & 1u) != 0u) depth[index] = 0u;
    if ((flags & 2u) != 0u) depth[index + VSM_LAYER_TEXELS] = 0u;
}

float decodeHeight(uint key) {
    if (key == 0u) return -1e9;
    return asfloat(key ^ ((key & 0x80000000u) != 0u ? 0x80000000u : 0xffffffffu));
}

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint2 entry = ((uint2*)pc.dirty_bda)[tid.z];
    uint flags = entry.x >> 16u;
    uint index = vsmDepthIndex(entry.y, tid.xy);
    uint* depth = (uint*)pc.depth_bda;
    uint2 dst = uint2(entry.y % VSM_POOL_TILES_X, entry.y / VSM_POOL_TILES_X) * VSM_PAGE_TEXELS + tid.xy;
    uint fixedDepth = depth[index];
    if ((flags & 1u) != 0u) {
        gStorageImages[pc.pool_slot][dst] = float4(decodeHeight(fixedDepth), 0.0, 0.0, 1.0);
    }
    if ((flags & 2u) != 0u) {
        uint merged = max(fixedDepth, depth[index + VSM_LAYER_TEXELS]);
        gStorageImages[pc.pool_slot][dst + uint2(0u, 2048u)] = float4(decodeHeight(merged), 0.0, 0.0, 1.0);
    }
}
