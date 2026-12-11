// 64-Bin Log-Luminance Histogram Auto-Exposure (`auto_exposure.slang`, ported from UE5 `PostProcessHistogram.usf`).
// - `cs_histogram`: Dispatched at half-res stride (`ceil(W/32) × ceil(H/32)` × `[16, 16, 1]` = ~0.015 ms).
//   Builds a 64-bin shared-memory log2-luminance histogram over `[-6.0, +6.0] EV` and atomically reduces into
//   `exposure_buf[0..63]`.
// - `cs_adapt`: Dispatched `[1, 1, 1]` × `[64, 1, 1]`. Trims dark 10% & bright 5% outliers, computes geometric
//   mean EV, performs instant warm-start on frame <= 1 (zero dark-to-bright startup ramp!), and applies smooth
//   asymmetric eye adaptation gently clamped around `cam.sky_and_exposure.w`!
import common;

struct ExposurePush {
    uint64_t camera_bda;
    uint64_t exposure_bda; // uint bins[64] (0..256B), float adapted_ev (64), target_ev (65), avg_lum (66), init_flag (67)
    uint hdr_slot;
    uint width;
    uint height;
    float delta_time;
};

[[vk::push_constant]] ConstantBuffer<ExposurePush> pc;

static const float MIN_LOG_LUM = -6.0;
static const float MAX_LOG_LUM =  6.0;
static const float INV_LOG_RANGE = 1.0 / (MAX_LOG_LUM - MIN_LOG_LUM);

groupshared uint sHist[64];

[shader("compute")]
[numthreads(16, 16, 1)]
void cs_histogram(uint3 tid : SV_DispatchThreadID, uint groupIndex : SV_GroupIndex) {
    if (groupIndex < 64u) sHist[groupIndex] = 0u;
    GroupMemoryBarrierWithGroupSync();

    uint2 px = tid.xy * 2u;
    if (px.x < pc.width && px.y < pc.height) {
        float3 hdr = gTextures[pc.hdr_slot].Load(int3(px, 0)).rgb;
        float lum = dot(max(hdr, 0.0), float3(0.2126, 0.7152, 0.0722));
        uint bin = 0u;
        if (lum > 1e-4) {
            float log_l = clamp((log2(lum) - MIN_LOG_LUM) * INV_LOG_RANGE, 0.0, 1.0);
            bin = min(uint(log_l * 62.0 + 1.0), 63u);
        }
        uint dummy;
        InterlockedAdd(sHist[bin], 1u, dummy);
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
    uint high_cut = (total * 95u) / 100u;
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
            float bin_log = MIN_LOG_LUM + ((float(i) - 0.5) / 62.0) * (MAX_LOG_LUM - MIN_LOG_LUM);
            weighted_sum += cnt * bin_log;
            weight_total += cnt;
        }
        running = next_r;
    }

    float avg_log_lum = (weight_total > 1.0) ? (weighted_sum / weight_total) : -1.5;
    float avg_lum = exp2(avg_log_lum);

    // Compute gentle automatic EV compensation around artist-authored `cam.sky_and_exposure.w` (`key = 0.24`)
    float base_ev = cam.sky_and_exposure.w + 0.25;
    float ideal_ev = log2(0.24 / max(avg_lum, 0.015));
    float offset_ev = clamp(ideal_ev - base_ev, -0.55, 0.55);
    float target_ev = base_ev + offset_ev;

    uint init_flag = buf[67];
    float prev_ev = asfloat(buf[64]);
    float adapted_ev = target_ev;
    if (init_flag != 0u && (cam.camera_flags & CAMERA_FLAG_RESET_HISTORY) == 0u) {
        float dt = clamp(pc.delta_time, 0.001, 0.1);
        float speed = (target_ev > prev_ev) ? 1.8 : 2.6;
        adapted_ev = lerp(prev_ev, target_ev, 1.0 - exp(-dt * speed));
    }

    buf[64] = asuint(adapted_ev);
    buf[65] = asuint(target_ev);
    buf[66] = asuint(avg_lum);
    buf[67] = 1u;
}
