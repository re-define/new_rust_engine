// Virtual Shadow Map (VSM) Screen-Space Page Request Marking Pass (`vsm_mark.slang`).
// Reconstructs camera-relative world position directly from canonical 64-bit `vis64_buf`
// Reverse-Z depth (zero `GBuf_WorldPos` bandwidth!) and marks ONLY visible virtual shadow pages!
import core.common;

struct VsmMarkPush {
    uint64_t camera_bda;
    uint64_t vsm_frame_bda;
    uint64_t vsm_wanted_bda; // page requests followed by fallback receiver mask
    uint64_t vis64_bda;
    uint width;
    uint height;
};

[[vk::push_constant]] ConstantBuffer<VsmMarkPush> pc;

// Wave-coalesced relaxed check-before-atomic bitwise OR: eliminates redundant L2 atomic
// serialization on monotone 0->1 masks (`wanted[0..9]` and `receivers[0..511]`).
void atomicOrWave(uint* dst, uint word, uint bitMask) {
    if (WaveActiveAllEqual(word)) {
        uint combined = WaveActiveBitOr(bitMask);
        if (WaveIsFirstLane() && (dst[word] & combined) != combined) {
            InterlockedOr(dst[word], combined);
        }
        return;
    }
    for (;;) {
        uint w = WaveReadLaneFirst(word);
        if (word == w) {
            uint combined = WaveActiveBitOr(bitMask);
            if (WaveIsFirstLane() && (dst[w] & combined) != combined) {
                InterlockedOr(dst[w], combined);
            }
            break;
        }
    }
}

void pushBitPair(uint* dst, uint word, uint bitMask, inout uint w0, inout uint m0, inout uint w1, inout uint m1) {
    if (m0 == 0u || w0 == word) {
        w0 = word;
        m0 |= bitMask;
    } else if (m1 == 0u || w1 == word) {
        w1 = word;
        m1 |= bitMask;
    } else if ((dst[word] & bitMask) != bitMask) {
        InterlockedOr(dst[word], bitMask);
    }
}

// Single-warp [8, 4, 1] 2x2 quad tile processing (16x8 px/WG, zero LDS, zero WG barriers).
[shader("compute")]
[numthreads(8, 4, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint2 base = tid.xy * 2u;
    uint2 p_xy[4];
    p_xy[0] = base;
    p_xy[1] = base + uint2(1u, 0u);
    p_xy[2] = base + uint2(0u, 1u);
    p_xy[3] = base + uint2(1u, 1u);

    uint validMask = 0u;
    float revZ[4];
    [unroll] for (uint k = 0u; k < 4u; ++k) revZ[k] = 0.0;

    if (base.x + 1u < pc.width && base.y + 1u < pc.height && (pc.width & 1u) == 0u) {
        // Aligned 128-bit LDG.E.128 loads: 8 lanes x 16 B = 1 exact 128 B cache line per row.
        uint4* vis128 = (uint4*)pc.vis64_bda;
        uint half_w = pc.width >> 1u;
        uint4 r0 = vis128[base.y * half_w + tid.x];
        uint4 r1 = vis128[(base.y + 1u) * half_w + tid.x];
        if ((r0.x | r0.y) != 0u) { validMask |= 1u; revZ[0] = asfloat(r0.y); }
        if ((r0.z | r0.w) != 0u) { validMask |= 2u; revZ[1] = asfloat(r0.w); }
        if ((r1.x | r1.y) != 0u) { validMask |= 4u; revZ[2] = asfloat(r1.y); }
        if ((r1.z | r1.w) != 0u) { validMask |= 8u; revZ[3] = asfloat(r1.w); }
    } else {
        uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
        [unroll]
        for (uint k = 0u; k < 4u; ++k) {
            if (p_xy[k].x < pc.width && p_xy[k].y < pc.height) {
                uint64_t v = vis64[p_xy[k].y * pc.width + p_xy[k].x];
                if (v != 0ull) {
                    validMask |= (1u << k);
                    revZ[k] = asfloat(uint(v >> 32ull));
                }
            }
        }
    }

    // All-sky 2x2 quad exits immediately before touching GpuCamera or GpuVsmFrame!
    if (validMask == 0u) return;

    GpuCamera* cam_ptr = (GpuCamera*)pc.camera_bda;
    GpuVsmFrame* vsm_ptr = (GpuVsmFrame*)pc.vsm_frame_bda;
    float4x4 inv_vp = cam_ptr->inv_view_proj;
    float3 cam_pos = cam_ptr->camera_world_pos.xyz;
    float4x4 far_svp = cam_ptr->shadow_view_proj_far;
    float4 w2s0 = vsm_ptr->world_to_sun[0];
    float4 w2s1 = vsm_ptr->world_to_sun[1];
    uint lim_x = vsm_ptr->limits.x;
    int n_i = int(lim_x);
    float half_pages = float(lim_x) * 0.5;
    float edge = half_pages - 0.75;
    float fadeStart = edge - VSM_BLEND_WIDTH;
    float2 inv_screen = float2(rcp(float(pc.width)), rcp(float(pc.height)));

    int2 lvl_xy[VSM_LEVELS];
    float lvl_pw[VSM_LEVELS];
    float lvl_inv_pw[VSM_LEVELS];
    [unroll]
    for (uint l = 0u; l < VSM_LEVELS; ++l) {
        int4 lv = vsm_ptr->levels[l];
        lvl_xy[l] = lv.xy;
        float pw = max(asfloat(lv.z), 1.0);
        lvl_pw[l] = pw;
        lvl_inv_pw[l] = rcp(pw);
    }

    uint* wanted = (uint*)pc.vsm_wanted_bda;
    uint* receivers = wanted + VSM_MASK_WORDS;

    uint r_word0 = 0u, r_mask0 = 0u, r_word1 = 0u, r_mask1 = 0u;
    uint w_word0 = 0u, w_mask0 = 0u, w_word1 = 0u, w_mask1 = 0u;

    [unroll]
    for (uint k = 0u; k < 4u; ++k) {
        if ((validMask & (1u << k)) == 0u) continue;
        float2 ndc = (float2(p_xy[k]) + 0.5) * inv_screen * 2.0 - 1.0;
        float4 wp4 = mul(inv_vp, float4(ndc, revZ[k], 1.0));
        float3 rel_pos = wp4.xyz / max(abs(wp4.w), 1e-6);

        float3 abs_wp = rel_pos + cam_pos;
        float4 abs_wp4 = float4(abs_wp, 1.0);
        float2 light_xy = float2(dot(w2s0, abs_wp4), dot(w2s1, abs_wp4));

        // Mark visible receivers inside the ±720m far-cascade frustum.
        float4 farClip = mul(far_svp, float4(rel_pos, 1.0));
        float2 farUv = farClip.xy * 0.5 + 0.5;
        if (all(farUv > 0.0) && all(farUv < 1.0) && farClip.z > 0.0 && farClip.z < 1.0) {
            uint2 tile = farReceiverTile(farUv);
            uint bit = tile.y * FAR_RECEIVER_SIDE + tile.x;
            pushBitPair(receivers, bit >> 5u, 1u << (bit & 31u), r_word0, r_mask0, r_word1, r_mask1);
        }

        // Unrolled dynamic-index-free 5-level clipmap selection + blend detection.
        uint first_l = VSM_LEVELS - 1u;
        float first_dmax = 0.0;
        float first_pw = lvl_pw[VSM_LEVELS - 1u];
        int2 first_xy = lvl_xy[VSM_LEVELS - 1u];
        float first_inv_pw = lvl_inv_pw[VSM_LEVELS - 1u];
        int2 next_xy = lvl_xy[VSM_LEVELS - 1u];
        float next_inv_pw = lvl_inv_pw[VSM_LEVELS - 1u];

        [unroll]
        for (uint l = 0u; l + 1u < VSM_LEVELS; ++l) {
            if (first_l == VSM_LEVELS - 1u) {
                float pw = lvl_pw[l];
                float2 clip_center = (float2(lvl_xy[l]) + half_pages) * pw;
                float2 d = abs(light_xy - clip_center);
                float dmax = max(d.x, d.y);
                if (dmax < edge * pw) {
                    first_l = l;
                    first_dmax = dmax;
                    first_pw = pw;
                    first_xy = lvl_xy[l];
                    first_inv_pw = lvl_inv_pw[l];
                    next_xy = lvl_xy[l + 1u];
                    next_inv_pw = lvl_inv_pw[l + 1u];
                }
            }
        }

        int2 lp0 = int2(floor(light_xy * first_inv_pw - float2(first_xy)));
        if (all(lp0 >= 0) && all(lp0 < n_i)) {
            uint vid = first_l * (VSM_GRID_SIDE * VSM_GRID_SIDE) + uint(lp0.y) * VSM_GRID_SIDE + uint(lp0.x);
            pushBitPair(wanted, vid >> 5u, 1u << (vid & 31u), w_word0, w_mask0, w_word1, w_mask1);
        }

        if (first_l + 1u < VSM_LEVELS && (first_dmax + VSM_BIAS_MAX >= fadeStart * first_pw)) {
            int2 lp1 = int2(floor(light_xy * next_inv_pw - float2(next_xy)));
            if (all(lp1 >= 0) && all(lp1 < n_i)) {
                uint vid = (first_l + 1u) * (VSM_GRID_SIDE * VSM_GRID_SIDE) + uint(lp1.y) * VSM_GRID_SIDE + uint(lp1.x);
                pushBitPair(wanted, vid >> 5u, 1u << (vid & 31u), w_word0, w_mask0, w_word1, w_mask1);
            }
        }
    }

    if (r_mask0 != 0u) atomicOrWave(receivers, r_word0, r_mask0);
    if (r_mask1 != 0u) atomicOrWave(receivers, r_word1, r_mask1);
    if (w_mask0 != 0u) atomicOrWave(wanted, w_word0, w_mask0);
    if (w_mask1 != 0u) atomicOrWave(wanted, w_word1, w_mask1);
}
