// Froxel light assignment. Stable index order keeps the stratified sampler's
// CDF reproducible across waves. Each cluster owns a count and a packed list.
// Directional lights share a single header following the cluster array.
import common;

struct LightGridPush {
    uint64_t camera_bda;
    uint64_t lights_bda;
    uint64_t light_grid_bda;
    uint light_count;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<LightGridPush> pc;

groupshared uint sCount;
groupshared uint sGlobalCount;
static const uint WORDS_PER_LANE = LG_MAX_LIGHTS / (32u * 32u);
groupshared uint sHits[LG_MAX_LIGHTS / 32u];
groupshared uint sSizes[32];
groupshared uint sIndices[LG_MAX_LIGHTS];

float3 unprojectNdcToView(GpuCamera cam, float2 ndc_xy, float view_z_pos) {
    // Reconstruct view-space ray at depth `view_z_pos` directly from perspective projection!
    float px = ndc_xy.x * view_z_pos / max(abs(cam.proj[0][0]), 1e-4);
    float py = ndc_xy.y * view_z_pos / max(abs(cam.proj[1][1]), 1e-4);
    // Account for Vulkan negative-Y projection flip if `proj[1][1] < 0`
    if (cam.proj[1][1] < 0.0) py = -py;
    return float3(px, py, -view_z_pos);
}

bool sphereIntersectsAabb(float3 center, float radius, float3 bmin, float3 bmax) {
    float3 q = clamp(center, bmin, bmax);
    float3 d = center - q;
    return dot(d, d) <= (radius * radius);
}

[shader("compute")]
[numthreads(32, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint lane : SV_GroupIndex) {
    uint cluster_idx = (groupID.z * LG_DIM_Y + groupID.y) * LG_DIM_X + groupID.x;
    uint* grid = (uint*)pc.light_grid_bda;
    uint base_off = cluster_idx * LG_STRIDE;

    if (lane == 0u) {
        sGlobalCount = 0u;
    }
    [unroll]
    for (uint k = 0; k < WORDS_PER_LANE; ++k) sHits[lane + k * 32u] = 0u;
    GroupMemoryBarrierWithGroupSync();

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuLight* lights = (GpuLight*)pc.lights_bda;
    uint total_lights = min(pc.light_count, LG_MAX_LIGHTS);

    // Exact view-space AABB for this 3D frustum froxel (exponential Z slice `[z0, z1]`)
    float z0 = LG_Z_NEAR * pow(LG_Z_FAR / LG_Z_NEAR, float(groupID.z) / float(LG_DIM_Z));
    float z1 = LG_Z_NEAR * pow(LG_Z_FAR / LG_Z_NEAR, float(groupID.z + 1u) / float(LG_DIM_Z));

    float2 ndc_min = (float2(groupID.xy) / float2(LG_DIM_X, LG_DIM_Y)) * 2.0 - 1.0;
    float2 ndc_max = (float2(groupID.xy + 1u) / float2(LG_DIM_X, LG_DIM_Y)) * 2.0 - 1.0;

    float3 c000 = unprojectNdcToView(cam, float2(ndc_min.x, ndc_min.y), z0);
    float3 c110 = unprojectNdcToView(cam, float2(ndc_max.x, ndc_max.y), z0);
    float3 c001 = unprojectNdcToView(cam, float2(ndc_min.x, ndc_min.y), z1);
    float3 c111 = unprojectNdcToView(cam, float2(ndc_max.x, ndc_max.y), z1);

    float3 aabb_min = min(min(c000, c110), min(c001, c111));
    float3 aabb_max = max(max(c000, c110), max(c001, c111));

    for (uint i = lane; i < total_lights; i += 32u) {
        GpuLight l = lights[i];
        uint ltype = (uint)(l.dir_and_type.w + 0.5);
        if (ltype == 0u || ltype == 6u) {
            // Snapshot extraction sorts the global prefix ahead of local lights.
            if (cluster_idx == 0u && i < LG_GLOBAL_WORDS - 1u) {
                grid[LG_GLOBAL_OFFSET + 1u + i] = i;
                InterlockedAdd(sGlobalCount, 1u);
            }
            continue;
        }
        float3 lv = mul(cam.view, float4(l.pos_and_range.xyz, 1.0)).xyz;
        float r = max(l.pos_and_range.w, 0.1);
        if (ltype == 5u) {
            r += 0.5 * max(l.shape_params.y, 0.0); // Expand tube light bounding sphere by half-length
        }
        if (sphereIntersectsAabb(lv, r, aabb_min, aabb_max)) {
            InterlockedOr(sHits[i >> 5u], 1u << (i & 31u));
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Exclusive scan of contiguous runs, independent of subgroup width.
    // Only the hit counters are shared for the prefix sum.
    uint base = lane * WORDS_PER_LANE;
    uint hits = 0u;
    [unroll]
    for (uint k = 0u; k < WORDS_PER_LANE; ++k) hits += countbits(sHits[base + k]);
    sSizes[lane] = hits;
    GroupMemoryBarrierWithGroupSync();
    uint first = 0u;
    [unroll]
    for (uint k = 0u; k < 32u; ++k) {
        if (k < lane) first += sSizes[k];
    }
    if (lane == 31u) sCount = first + hits;
    [unroll]
    for (uint k = 0u; k < WORDS_PER_LANE; ++k) {
        uint mask = sHits[base + k];
        while (mask != 0u) {
            sIndices[first++] = ((base + k) << 5u) | uint(firstbitlow(mask));
            mask &= mask - 1u;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    for (uint i = lane * LG_PER_WORD; i < sCount; i += 32u * LG_PER_WORD) {
        uint packed = 0u;
        [unroll]
        for (uint k = 0u; k < LG_PER_WORD; ++k) {
            if (i + k < sCount) packed |= sIndices[i + k] << (k * LG_INDEX_BITS);
        }
        grid[base_off + 1u + i / LG_PER_WORD] = packed;
    }
    if (lane == 0u) {
        grid[base_off] = sCount;
        if (cluster_idx == 0u) grid[LG_GLOBAL_OFFSET] = sGlobalCount;
    }
}
