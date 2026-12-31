// Coherent spatial + octahedral direction counting sort for Gi12 primary rays.
// Groups rays into 16 (4x4) screen tiles x 64 octahedral direction cones = 1024 bins
// so every 32-lane RT warp traces spatially adjacent rays inside the same ~28-degree cone.
// Output buffer layout (`pc.historyDst`):
//   [0 .. 1024):     histogram counts -> exclusive prefix cursors
//   [1024 .. 1024+N): sorted slot indices into `pc.work[4 + slot]`
import core.common;
#include "lighting/radiance/probe_support.slang"

struct GiPush {
    uint64_t camera, vis, tlas, probes, scratch, cache, work, rayLights, directional, historySrc, historyDst, bindings;
    uint64_t exitance;
    uint indirect, gbuf, noise, sky, motion, phase;
};
[[vk::push_constant]] ConstantBuffer<GiPush> pc;

uint giRayBin(GpuCamera cam, uint slot) {
    uint3 job = decodeJob(((uint*)pc.work)[4u + slot]);
    Probe p = ((Probe*)pc.probes)[job.x];
    uint2 size = cam.screen_and_counts.xy;
    uint2 px = seedPixel(p, size.x);
    uint tx = min((px.x * 4u) / max(size.x, 1u), 3u);
    uint ty = min((px.y * 4u) / max(size.y, 1u), 3u);
    return (((ty << 2u) | tx) << 6u) | (job.y & 63u);
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_bin_count(uint3 id : SV_DispatchThreadID) {
    uint slot = linearThread64(id);
    if (slot >= ((uint*)pc.work)[3]) return;
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint bin = giRayBin(cam, slot);
    uint* counts = (uint*)pc.historyDst;
    // Subgroup-coalesced histogram update avoids atomic contention on matching bins.
    for (;;) {
        uint target = WaveReadLaneFirst(bin);
        if (bin == target) {
            uint n = WaveActiveCountBits(true);
            if (WaveIsFirstLane()) {
                InterlockedAdd(counts[target], n);
            }
            break;
        }
    }
}

groupshared uint sBinTotals[256];

[shader("compute")]
[numthreads(256, 1, 1)]
void cs_bin_prefix(uint lane : SV_GroupIndex) {
    static_assert(GI_BIN_COUNT == 256u * 4u, "Gi12 prefix scans four counters per lane");
    uint* counts = (uint*)pc.historyDst;
    uint base = lane * 4u;
    uint c0 = counts[base + 0u];
    uint c1 = counts[base + 1u];
    uint c2 = counts[base + 2u];
    uint c3 = counts[base + 3u];
    uint sum = c0 + c1 + c2 + c3;
    sBinTotals[lane] = sum;
    GroupMemoryBarrierWithGroupSync();

    // Hillis-Steele exclusive scan over 256 partial sums in LDS.
    [unroll]
    for (uint step = 1u; step < 256u; step <<= 1u) {
        uint add = (lane >= step) ? sBinTotals[lane - step] : 0u;
        GroupMemoryBarrierWithGroupSync();
        sBinTotals[lane] += add;
        GroupMemoryBarrierWithGroupSync();
    }

    uint off = (lane > 0u) ? sBinTotals[lane - 1u] : 0u;
    counts[base + 0u] = off;
    counts[base + 1u] = off + c0;
    counts[base + 2u] = off + c0 + c1;
    counts[base + 3u] = off + c0 + c1 + c2;
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_bin_scatter(uint3 id : SV_DispatchThreadID) {
    uint slot = linearThread64(id);
    if (slot >= ((uint*)pc.work)[3]) return;
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint bin = giRayBin(cam, slot);
    uint* cursors = (uint*)pc.historyDst;
    uint* sorted = cursors + GI_BIN_COUNT;
    for (;;) {
        uint target = WaveReadLaneFirst(bin);
        if (bin == target) {
            uint n = WaveActiveCountBits(true);
            uint rank = WavePrefixCountBits(true);
            uint base = 0u;
            if (WaveIsFirstLane()) {
                InterlockedAdd(cursors[target], n, base);
            }
            base = WaveReadLaneFirst(base);
            sorted[base + rank] = slot;
            break;
        }
    }
}
