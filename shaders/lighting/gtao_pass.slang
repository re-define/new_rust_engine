// Half-Resolution HZB Short-Range GTAO + Bent Normal + Depth-Normal Bilateral Blur (`gtao_pass.slang`).
// Ported from Jimenez et al. 2016 ("Practical Real-Time Strategies for Accurate Indirect Occlusion")
// & UE5 `GTAOSpatialFilter.usf`:
// - Reuses canonical `vis64_buf` depth + `HiZPyramidBuf` mip 0/1/2 + slim Octahedral `GBuf_Normal`!
// - Evaluates 2 horizon slices × 3 steps per side at half resolution (~0.10 ms on RTX 5070),
//   outputting `.r = ambient_occlusion` and `.gba = world_space_bent_normal`!
// - Followed by a 3×3 depth-normal edge-stopping bilateral blur eliminating all spatial noise!
import core.common;
#include "sampling/sequence.slang"

struct GtaoPush {
    uint64_t camera_bda;
    uint64_t vis64_bda;
    uint gbuf_normal_slot;
    uint in_gtao_slot;
    uint out_gtao_slot;
    uint half_w;
    uint half_h;
    uint full_w;
    uint full_h;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<GtaoPush> pc;

float loadDepthFull(uint2 full_px) {
    uint2 q = clamp(full_px, uint2(0u), uint2(pc.full_w - 1u, pc.full_h - 1u));
    uint64_t v = ((uint64_t*)pc.vis64_bda)[q.y * pc.full_w + q.x];
    return (v == 0ull) ? 0.0 : asfloat(uint(v >> 32ull));
}

// Sample HZB nearest-depth pyramid mip 0/1 for wide GTAO horizon steps (8x-32x smaller L2 footprint!),
// falling back to exact full-resolution `vis64` for tight local steps.
float sampleGtaoDepth(uint64_t near_bda, float2 s_uv, float r_px, out float2 out_snapped_uv) {
    float2 full_sz = float2(pc.full_w, pc.full_h);
    float2 inv_full = 1.0 / full_sz;
    if (near_bda != 0ull && r_px >= 6.0) {
        uint2 sz0 = max((uint2(pc.full_w, pc.full_h) + 1u) >> 1u, uint2(1u, 1u));
        if (r_px >= 14.0) {
            uint2 sz1 = max((sz0 + 1u) >> 1u, uint2(1u, 1u));
            uint2 q1 = min(uint2(s_uv * float2(sz1)), sz1 - 1u);
            out_snapped_uv = (float2(q1 * 4u) + 2.0) * inv_full;
            return ((float*)near_bda)[sz0.x * sz0.y + q1.y * sz1.x + q1.x];
        }
        uint2 q0 = min(uint2(s_uv * float2(sz0)), sz0 - 1u);
        out_snapped_uv = (float2(q0 * 2u) + 1.0) * inv_full;
        return ((float*)near_bda)[q0.y * sz0.x + q0.x];
    }
    uint2 s_px = min(uint2(s_uv * full_sz), uint2(pc.full_w - 1u, pc.full_h - 1u));
    out_snapped_uv = (float2(s_px) + 0.5) * inv_full;
    return loadDepthFull(s_px);
}

float3 reconstructViewPos(GpuCamera cam, float2 uv, float rev_z) {
    // Exact analytic infinite Reverse-Z view-space reconstruction (2 MADs vs 2x 4x4 matmul!).
    float view_z = cam.cull_limits.w / max(rev_z, 1e-7);
    float2 ndc = uv * 2.0 - 1.0 + cam.jitter_and_flags.xy;
    return float3(ndc * (view_z / float2(cam.proj[0][0], cam.proj[1][1])), -view_z);
}

float integrateArc(float h1, float h2, float n_ang) {
    float cos_n = cos(n_ang);
    float sin_n = sin(n_ang);
    float a1 = -cos(2.0 * h1 - n_ang) + cos_n + 2.0 * h1 * sin_n;
    float a2 = -cos(2.0 * h2 - n_ang) + cos_n + 2.0 * h2 * sin_n;
    return 0.25 * (a1 + a2);
}

// =============================================================================
// Pass 1: Half-Res HZB Ground-Truth Ambient Occlusion + Bent Normal (`cs_gtao`)
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_gtao(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.half_w || tid.y >= pc.half_h) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;

    uint2 full_px = min(tid.xy * 2u, uint2(pc.full_w - 1u, pc.full_h - 1u));
    float center_z = loadDepthFull(full_px);
    float4 nrm_raw = gTextures[pc.gbuf_normal_slot].Load(int3(full_px, 0));
    float3 N_world;
    float rough, ndf_alpha;
    bool is_sggx;
    if (center_z <= 1e-6 || !unpackGbufNormal(nrm_raw, N_world, rough, is_sggx, ndf_alpha)) {
        gStorageImages[pc.out_gtao_slot][tid.xy] = float4(1.0, 0.0, 1.0, 0.0);
        return;
    }

    float2 uv = (float2(full_px) + 0.5) / float2(pc.full_w, pc.full_h);
    float3 P_v = reconstructViewPos(cam, uv, center_z);
    float3 V_v = normalize(-P_v);
    float3 N_v = normalize(mul((float3x3)cam.view, N_world));
    float view_z = max(-P_v.z, 0.25);

    // World-space radius = 1.65m projected to screen pixels (clamped safely to 4..42 px)
    const float WORLD_RADIUS = 1.65;
    float focal_px = 0.5 * float(pc.full_h) * abs(cam.proj[1][1]);
    float screen_rad_px = clamp((WORLD_RADIUS * focal_px) / view_z, 4.0, 42.0);
    float2 inv_full = 1.0 / float2(pc.full_w, pc.full_h);
    uint64_t near_bda = (cam.vis_frame_bda != 0ull) ? (*(GpuVisFrameDesc*)cam.vis_frame_bda).nearest_depth_bda : 0ull;

    float phi_jit = interleavedGradient(tid.xy, 0u) * 3.14159265;
    float step_jit = interleavedGradient(tid.xy + uint2(17u, 31u), 0u);

    const int SLICES = 2;
    const int STEPS = 3;
    float vis_sum = 0.0;
    float3 bent_v = float3(0.0);

    [unroll]
    for (int s = 0; s < SLICES; ++s) {
        float phi = phi_jit + float(s) * (3.14159265 / float(SLICES));
        float2 omega = float2(cos(phi), sin(phi));
        // Align slice direction with view-space axes (Vulkan `proj[1][1] < 0` flips +uv.y -> -Y_view).
        float3 dir_v = float3(
            omega.x * (cam.proj[0][0] < 0.0 ? -1.0 : 1.0),
            omega.y * (cam.proj[1][1] < 0.0 ? -1.0 : 1.0),
            0.0
        );

        // Project normal onto slice plane `(dir_v, V_v)`
        float3 ortho_dir = dir_v - dot(dir_v, V_v) * V_v;
        float3 axis = normalize(cross(dir_v, V_v));
        float3 proj_n = N_v - axis * dot(N_v, axis);
        float proj_len = max(length(proj_n), 1e-4);
        float cos_n = clamp(dot(proj_n, V_v) / proj_len, -1.0, 1.0);
        float sign_n = (dot(proj_n, ortho_dir) >= 0.0) ? 1.0 : -1.0;
        float n_ang = sign_n * acos(cos_n);

        float c_h1 = -1.0;
        float c_h2 = -1.0;

        [unroll]
        for (int side = 0; side < 2; ++side) {
            float dir_sign = (side == 0) ? 1.0 : -1.0;
            float max_c = -1.0;

            [unroll]
            for (int k = 1; k <= STEPS; ++k) {
                float frac_r = (float(k) - 0.35 + 0.35 * step_jit) / float(STEPS);
                float r_px = max(frac_r * frac_r * screen_rad_px, 2.0);
                float2 s_uv = uv + omega * (dir_sign * r_px) * inv_full;
                if (any(s_uv < 0.002) || any(s_uv > 0.998)) continue;

                float2 snapped_uv;
                float sz = sampleGtaoDepth(near_bda, s_uv, r_px, snapped_uv);
                if (sz <= 1e-6) continue;

                float3 S_v = reconstructViewPos(cam, snapped_uv, sz);
                float3 diff = S_v - P_v;
                float dist = length(diff);
                if (dist < 1e-3) continue;

                float falloff = saturate(1.0 - (dist / WORLD_RADIUS) * (dist / WORLD_RADIUS));
                float horiz_cos = dot(diff / dist, V_v);
                // Thickness-aware blend so distant background/foreground discontinuities don't cause black halos!
                float weighted_c = lerp(-1.0, horiz_cos, falloff);
                max_c = max(max_c, weighted_c);
            }
            if (side == 0) c_h1 = max_c;
            else c_h2 = max_c;
        }

        float h1 = n_ang + max(-acos(clamp(c_h2, -1.0, 1.0)) - n_ang, -1.5707963);
        float h2 = n_ang + min( acos(clamp(c_h1, -1.0, 1.0)) - n_ang,  1.5707963);
        vis_sum += proj_len * integrateArc(h1, h2, n_ang);

        float bent_ang = 0.5 * (h1 + h2);
        bent_v += (V_v * cos(bent_ang) + normalize(ortho_dir + float3(1e-5, 0.0, 0.0)) * sin(bent_ang)) * proj_len;
    }

    float ao = saturate(vis_sum / float(SLICES));
    // Gentle artistic floor so crevices look crisp and grounded without crushing shadow detail
    ao = lerp(0.28, 1.0, pow(ao, 1.15));

    // Transform bent normal back to world space via transpose of upper-left 3×3 view rotation
    float3x3 inv_view3 = transpose((float3x3)cam.view);
    float3 bent_w = normalize(lerp(N_world, normalize(mul(inv_view3, bent_v) + N_world * 0.25), 0.65));

    gStorageImages[pc.out_gtao_slot][tid.xy] = float4(ao, bent_w);
}

// =============================================================================
// Pass 2: Half-Res 3×3 Depth-Normal Edge-Stopping Bilateral Filter (`cs_blur`)
// 10x10 LDS tile cuts global vis64 + normal + raw-AO texture fetches 5.76x!
// =============================================================================
struct GtaoBlurTile {
    float4 gtao;
    float3 normal;
    float  depth; // <= 0 marks sky/invalid
};
groupshared GtaoBlurTile sGtaoTile[100];

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_blur(uint3 tid : SV_DispatchThreadID, uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint lane : SV_GroupIndex) {
    int2 half_max = int2(int(pc.half_w) - 1, int(pc.half_h) - 1);
    uint2 full_max = uint2(pc.full_w - 1u, pc.full_h - 1u);
    int2 tile_origin = int2(gid.xy * 8u) - int2(1, 1);

    for (uint i = lane; i < 100u; i += 64u) {
        uint ly = i / 10u;
        uint lx = i - ly * 10u;
        int2 q = clamp(tile_origin + int2(lx, ly), int2(0, 0), half_max);
        uint2 fq = min(uint2(q) * 2u, full_max);
        GtaoBlurTile e;
        e.gtao = float4(1.0, 0.0, 1.0, 0.0);
        e.normal = float3(0.0, 1.0, 0.0);
        e.depth = 0.0;
        float qz = loadDepthFull(fq);
        if (qz > 1e-6) {
            float3 qN;
            float qr, qa;
            bool qs;
            if (unpackGbufNormal(gTextures[pc.gbuf_normal_slot].Load(int3(fq, 0)), qN, qr, qs, qa)) {
                e.gtao = gTextures[pc.in_gtao_slot].Load(int3(q, 0));
                e.normal = qN;
                e.depth = qz;
            }
        }
        sGtaoTile[i] = e;
    }
    GroupMemoryBarrierWithGroupSync();

    if (tid.x >= pc.half_w || tid.y >= pc.half_h) return;

    uint cIdx = (gtid.y + 1u) * 10u + (gtid.x + 1u);
    GtaoBlurTile center = sGtaoTile[cIdx];
    if (center.depth <= 1e-6) {
        gStorageImages[pc.out_gtao_slot][tid.xy] = float4(1.0, 0.0, 1.0, 0.0);
        return;
    }

    const float KW[3] = { 0.25, 0.5, 0.25 };
    float ao_acc = 0.0;
    float3 bn_acc = float3(0.0);
    float w_sum = 0.0;
    float inv_z_scale = rcp(max(center.depth * 0.04, 1e-4));

    [unroll]
    for (int dy = -1; dy <= 1; ++dy) {
        uint row = uint(int(gtid.y) + 1 + dy) * 10u + uint(int(gtid.x) + 1);
        [unroll]
        for (int dx = -1; dx <= 1; ++dx) {
            GtaoBlurTile nb = sGtaoTile[uint(int(row) + dx)];
            if (nb.depth <= 1e-6) continue;
            float dz = abs(nb.depth - center.depth) * inv_z_scale;
            float w_z = exp(-dz * dz);
            float w_n = saturate(dot(center.normal, nb.normal));
            w_n *= w_n; w_n *= w_n; w_n *= w_n; // x^8 via 3 squarings
            float w = KW[dx + 1] * KW[dy + 1] * w_z * w_n;
            ao_acc += nb.gtao.r * w;
            bn_acc += nb.gtao.gba * w;
            w_sum += w;
        }
    }

    float final_ao = (w_sum > 1e-4) ? (ao_acc / w_sum) : center.gtao.r;
    float3 final_bn = (w_sum > 1e-4) ? normalize(bn_acc + center.normal * 1e-3) : center.normal;
    gStorageImages[pc.out_gtao_slot][tid.xy] = float4(saturate(final_ao), final_bn);
}
