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

// A cluster is a truncated pyramid. Off-axis, its enclosing AABB can
// accept many lights behind a side plane. Also account for the actual
// jittered raster ray and the clamped near-depth slice.
struct Froxel {
    float2 lo, hi, loLength, hiLength;
    float3 bmin,bmax;
};
Froxel makeFroxel(GpuCamera cam,uint3 index) {
    float2 dims=float2(LG_DIM_X, LG_DIM_Y);
    float2 center=(float2(index.xy)+0.5)*2.0/dims-1.0+cam.jitter_and_flags.xy;
    float2 projection=float2(cam.proj[0][0],cam.proj[1][1]);
    float2 slope=center/projection;
    float2 halfWidth=1.0/(dims*abs(projection));
    float2 depth = LG_Z_NEAR * pow(LG_Z_FAR/LG_Z_NEAR, (float(index.z)+float2(0,1))/float(LG_DIM_Z));
    if (index.z==0) depth.x=0;
    Froxel f;
    f.lo=slope-halfWidth;
    f.hi=slope+halfWidth;
    f.loLength=sqrt(1.0+f.lo*f.lo);
    f.hiLength=sqrt(1.0+f.hi*f.hi);
    f.bmin=float3(min(f.lo*depth.x, f.lo*depth.y), -depth.y);
    f.bmax=float3(max(f.hi*depth.x, f.hi*depth.y), -depth.x);
    return f;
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

    Froxel f = makeFroxel(cam,groupID);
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
        if (sphereIntersectsAabb(lv, r, f.bmin, f.bmax)
            && all(lv.xy + lv.z*f.lo >= -r*f.loLength)
            && all(lv.xy + lv.z*f.hi <= r*f.hiLength)) {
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
