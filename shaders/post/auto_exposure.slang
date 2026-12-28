// Meter post-TAA scene luminance at half resolution. One group reduces
// the histogram, removes outliers, adapts in stops and clears every bin.
import core.common;
#include "core/camera_response.slang"

struct ExposurePush {
    uint64_t camera_bda;
    uint64_t exposure_bda; // uint bins[64] (0..256B), float adapted_ev (64), target_ev (65), avg_lum (66), frame stamp (67)
    uint hdr_slot;
    uint width;
    uint height;
    float delta_time;
};

[[vk::push_constant]] ConstantBuffer<ExposurePush> pc;

groupshared uint sHist[64];

[shader("compute")]
[numthreads(16, 16, 1)]
void cs_histogram(uint3 tid : SV_DispatchThreadID, uint groupIndex : SV_GroupIndex) {
    if (groupIndex < 64u) sHist[groupIndex] = 0u;
    GroupMemoryBarrierWithGroupSync();

    // Temporal 2x2 sub-quad jitter prevents thin 1px emissives from strobing exposure,
    // and wave-coalesced LDS atomics collapse uniform sky/wall warps from 32 conflicts to 1.
    uint frame = (*(GpuCamera*)pc.camera_bda).screen_and_counts.w;
    uint2 jitter = uint2(frame & 1u, (frame >> 1u) & 1u);
    uint2 px = tid.xy * 2u + jitter;
    if (px.x < pc.width && px.y < pc.height) {
        float3 hdr = gTextures[pc.hdr_slot].Load(int3(px, 0)).rgb;
        uint bin = luminanceBin(hdr);
        if (WaveActiveAllEqual(bin)) {
            uint n = WaveActiveCountBits(true);
            if (WaveIsFirstLane()) {
                uint dummy;
                InterlockedAdd(sHist[bin], n, dummy);
            }
        } else {
            uint dummy;
            InterlockedAdd(sHist[bin], 1u, dummy);
        }
    }

    GroupMemoryBarrierWithGroupSync();
    if (groupIndex < 64u && sHist[groupIndex] > 0u) {
        uint* buf = (uint*)pc.exposure_bda;
        uint dummy;
        InterlockedAdd(buf[groupIndex], sHist[groupIndex], dummy);
    }
}

groupshared uint sCounts[64];

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_adapt(uint lane : SV_GroupIndex) {
    uint* buf = (uint*)pc.exposure_bda;
    sCounts[lane] = buf[lane];
    buf[lane] = 0u; // Clear histogram bins cleanly for next frame!
    GroupMemoryBarrierWithGroupSync();

    if (lane != 0u) return;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint total = 0u;
    for (uint i = 1u; i < 64u; ++i) {
        total += sCounts[i];
    }

    // Trim dark 10% and bright 5% outlier bins for rock-steady cinematic exposure!
    uint low_cut = total / 10u;
    uint high_cut = total-total/20u;
    uint running = 0u;
    float weighted_sum = 0.0;
    float weight_total = 0.0;

    for (uint i = 1u; i < 64u; ++i) {
        uint c = sCounts[i];
        uint next_r = running + c;
        uint lo = max(running, low_cut);
        uint hi = min(next_r, high_cut);
        if (hi > lo) {
            float cnt = float(hi - lo);
            float bin_log = binLogLuminance(i);
            weighted_sum += cnt * bin_log;
            weight_total += cnt;
        }
        running = next_r;
    }

    float base=cam.camera_response.x;
    float key=cam.camera_response.y;
    float limit=cam.camera_response.z;
    float avg=weight_total>=16.0 ? exp2(weighted_sum/weight_total) : 0;
    float prev=asfloat(buf[64]);
    uint frame=cam.screen_and_counts.w;
    // Snap exposure only on explicit discontinuities / startup / skipped frames (`RESET_PROBES`),
    // never on continuous interactive fast mouse turns (`CAMERA_CUT`), which should adapt smoothly.
    bool reset=buf[67]==0 || buf[67]!=frame || (cam.camera_flags&CAMERA_FLAG_RESET_PROBES)!=0 || !isfinite(prev);
    float target=avg>0 ? clamp(log2(key/max(avg,0.0001)),base-limit,base+limit) : (reset ? base : prev);
    buf[64]=asuint(adaptTo(prev,target,pc.delta_time,reset));
    buf[65]=asuint(target);
    buf[66]=asuint(avg);
    buf[67]=frame+1;
}
