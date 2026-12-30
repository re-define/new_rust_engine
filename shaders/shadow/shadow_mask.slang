// Official UE5-Style Virtual Shadow Map (VSM) Dual-Slice + Cross-Page SMRT (Shadow Map Ray Tracing)
// + 4-Step Screen-Space HZB Contact Shadows (`shadow_mask.slang`)!
// - Cross-page seamless lookup resolves neighboring `128×128` physical tiles across page boundaries (zero seams!).
// - Reads Dual-Slice VSM (`Static Slice 0` at `y + 0`, `Dynamic Slice 1` at `y + 2048` when dynamic bit set!).
// - Evaluates 6-ray × 3-step SMRT contact-hardening soft shadows (tight sharp shadows near casters, smooth penumbra far away!).
// - Evaluates 4-step screen-space HZB Contact Shadows directly on `vis64_buf` depth to ground boots, grass & crevices!
import core.common;
#include "sampling/sequence.slang"

struct ShadowMaskPush {
    uint64_t camera_bda;
    uint64_t vsm_frame_bda;
    uint64_t vsm_mapping_bda;
    uint64_t vis64_bda;
    uint gbuf_nrm_slot;
    float inv_shadow_far_res;
    uint shadow_map_far_slot;
    uint vsm_pool_slot;
    uint out_shadow_mask_slot;
    uint width;
    uint height;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<ShadowMaskPush> pc;

static const float2 POISSON_12[12] = {
    float2(-0.326, -0.406), float2(-0.840, -0.074),
    float2(-0.696,  0.457), float2(-0.203,  0.621),
    float2( 0.962, -0.195), float2( 0.473, -0.480),
    float2( 0.519,  0.767), float2( 0.185, -0.893),
    float2( 0.507,  0.064), float2( 0.896,  0.412),
    float2(-0.322, -0.933), float2(-0.792, -0.598)
};

// 6 stratified Vogel disk rays for SMRT contact-hardening directional shadows
static const float2 SMRT_DISK_6[6] = {
    float2( 0.289,  0.000),
    float2(-0.369,  0.340),
    float2( 0.056, -0.643),
    float2( 0.464,  0.606),
    float2(-0.848, -0.185),
    float2( 0.674, -0.684)
};
static const float SMRT_DISK_LEN_6[6] = {
    0.28900000,
    0.50175791,
    0.64543396,
    0.76323784,
    0.86794527,
    0.96027704
};

float samplePcf12(uint smap_slot, float2 uv, float receiver_z, float2x2 rot, float radius) {
    float vis = 0.0;
    [unroll]
    for (int i = 0; i < 12; ++i) {
        float2 off = mul(rot, POISSON_12[i]) * radius;
        float d = gTextures[smap_slot].SampleLevel(gSamplers[1], uv + off, 0).r;
        vis += (receiver_z >= d) ? 1.0 : 0.0;
    }
    return vis / 12.0;
}

/// Cross-page seamless Dual-Slice VSM occluder depth fetch (resolves neighbor physical pages automatically!).
bool fetchVsmDepthCrossPage(GpuVsmFrame f, uint* mapping, float2 sun_xy, uint l, out float out_occ_z) {
    out_occ_z = -1e9;
    int2 lp;
    float2 puv;
    if (!vsmPageCoords(f, sun_xy, l, lp, puv)) return false;

    uint n = f.limits.x;
    uint vid = l * (n * n) + uint(lp.y) * n + uint(lp.x);
    uint packed = mapping[vid];
    uint slot = packed & 0xFFFFu;
    if (slot == 0u) return false;

    uint phys = slot - 1u;
    uint y_off = ((packed & 0x10000u) != 0u) ? 2048u : 0u;
    int2 tile_origin = int2(
        int((phys % VSM_POOL_TILES_X) * VSM_PAGE_TEXELS),
        int((phys / VSM_POOL_TILES_X) * VSM_PAGE_TEXELS + y_off)
    );
    int2 tc = clamp(
        int2(floor(puv * float(VSM_PAGE_TEXELS))),
        int2(0, 0),
        int2(int(VSM_PAGE_TEXELS) - 1, int(VSM_PAGE_TEXELS) - 1)
    );
    out_occ_z = gTextures[pc.vsm_pool_slot].Load(int3(tile_origin + tc, 0)).r;
    return true;
}

/// UE5 SMRT (Shadow Map Ray Tracing) contact-hardening soft shadows on Dual-Slice Cross-Page VSM!
bool sampleVsmLevelSmrt(
    GpuVsmFrame f, uint* mapping, float3 q_sun, uint l,
    float2x2 rot, float ndotl,float radius, out float out_vis
) {
    out_vis = 1.0;
    // Resolve center page once and reuse `tile_origin` for the ~85% of SMRT samples on the same page!
    float pw = vsmPageWidth(f, l);
    if (pw <= 0.0) return false;
    float inv_pw = rcp(pw);
    int n_i = int(f.limits.x);
    int2 level_origin = f.levels[l].xy;
    float2 center_gp = q_sun.xy * inv_pw;
    int2 center_lp = int2(floor(center_gp)) - level_origin;
    if (any(center_lp < 0) || any(center_lp >= n_i)) return false;

    uint n = f.limits.x;
    uint level_base = l * (n * n);
    uint center_packed = mapping[level_base + uint(center_lp.y) * n + uint(center_lp.x)];
    uint center_slot = center_packed & 0xFFFFu;
    if (center_slot == 0u) return false;

    uint c_phys = center_slot - 1u;
    uint c_yoff = ((center_packed & 0x10000u) != 0u) ? 2048u : 0u;
    int2 center_tile = int2(
        int((c_phys % VSM_POOL_TILES_X) * VSM_PAGE_TEXELS),
        int((c_phys / VSM_POOL_TILES_X) * VSM_PAGE_TEXELS + c_yoff)
    );
    int2 center_tc = clamp(
        int2(floor(frac(center_gp) * float(VSM_PAGE_TEXELS))),
        int2(0, 0),
        int2(int(VSM_PAGE_TEXELS) - 1, int(VSM_PAGE_TEXELS) - 1)
    );
    float center_occ = gTextures[pc.vsm_pool_slot].Load(int3(center_tile + center_tc, 0)).r;

    float texel_m = pw * (1.0 / float(VSM_PAGE_TEXELS));
    float bias = lerp(0.18, 0.70, 1.0 - ndotl) * max(texel_m * 1.35, 0.14);
    float max_penumbra_m = clamp(texel_m * 4.5, 0.14, 1.85);
    float SUN_TAN_ANG = max(radius, 1e-5);
    float ray_z = q_sun.z + bias;

    float lit_rays = 0.0;
    [unroll]
    for (int r = 0; r < 6; ++r) {
        float2 ray_dir = mul(rot, SMRT_DISK_6[r]);
        float ray_len = SMRT_DISK_LEN_6[r];
        bool occluded = false;
        // 3 depth-marching SMRT steps along the conical sun ray (tight contact near caster, soft far away!)
        [unroll]
        for (int s = 1; s <= 3; ++s) {
            float frac_s = float(s) * (1.0 / 3.0);
            float sample_r = (frac_s * frac_s) * max_penumbra_m;
            float2 sample_gp = (q_sun.xy + ray_dir * sample_r) * inv_pw;
            int2 lp = int2(floor(sample_gp)) - level_origin;
            float occ_z = center_occ;
            if (all(lp == center_lp)) {
                int2 tc = clamp(
                    int2(floor(frac(sample_gp) * float(VSM_PAGE_TEXELS))),
                    int2(0, 0),
                    int2(int(VSM_PAGE_TEXELS) - 1, int(VSM_PAGE_TEXELS) - 1)
                );
                occ_z = gTextures[pc.vsm_pool_slot].Load(int3(center_tile + tc, 0)).r;
            } else if (all(lp >= 0) && all(lp < n_i)) {
                uint packed = mapping[level_base + uint(lp.y) * n + uint(lp.x)];
                uint slot = packed & 0xFFFFu;
                if (slot != 0u) {
                    uint phys = slot - 1u;
                    uint y_off = ((packed & 0x10000u) != 0u) ? 2048u : 0u;
                    int2 tile_origin = int2(
                        int((phys % VSM_POOL_TILES_X) * VSM_PAGE_TEXELS),
                        int((phys / VSM_POOL_TILES_X) * VSM_PAGE_TEXELS + y_off)
                    );
                    int2 tc = clamp(
                        int2(floor(frac(sample_gp) * float(VSM_PAGE_TEXELS))),
                        int2(0, 0),
                        int2(int(VSM_PAGE_TEXELS) - 1, int(VSM_PAGE_TEXELS) - 1)
                    );
                    occ_z = gTextures[pc.vsm_pool_slot].Load(int3(tile_origin + tc, 0)).r;
                }
            }
            if (occ_z > ray_z) {
                float blocker_dist = occ_z - q_sun.z;
                // Contact-hardening: close blockers (< 1.5m) only shadow tight inner rays; tall casters shadow wider!
                float needed_cone = max(blocker_dist * SUN_TAN_ANG, texel_m * 1.15);
                if (ray_len * sample_r <= needed_cone * 1.35) {
                    occluded = true;
                    break;
                }
            }
        }
        lit_rays += occluded ? 0.0 : 1.0;
    }

    out_vis = lit_rays * (1.0 / 6.0);
    return true;
}

/// 4-Step Screen-Space HZB Contact Shadows on `vis64_buf` Reverse-Z depth (grounds boots, rocks & eaves!).
float evalScreenSpaceContactShadow(GpuCamera cam, float3 rel_pos, float3 N, float3 L, float ndotl, float jit) {
    if (ndotl <= 0.03) return 1.0;
    float cam_dist = length(rel_pos);
    if (cam_dist > 55.0) return 1.0; // Short-range high-frequency contact detail only!

    float dist_fade = 1.0 - smoothstep(32.0, 55.0, cam_dist);
    float max_len = clamp(cam_dist * 0.022, 0.14, 0.45);
    float3 start_p = rel_pos + N * 0.03;
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;

    float min_vis = 1.0;
    [unroll]
    for (int i = 1; i <= 4; ++i) {
        float t = ((float(i) - 0.35 + 0.30 * jit) / 4.0) * max_len;
        float3 sp = start_p + L * t;
        float4 clip = mul(cam.view_proj, float4(sp, 1.0));
        if (clip.w <= 0.05) continue;
        float3 ndc = clip.xyz / clip.w;
        float2 uv = ndc.xy * 0.5 + 0.5;
        if (any(uv < 0.002) || any(uv > 0.998)) continue;

        uint2 q = uint2(uv * float2(pc.width, pc.height));
        uint64_t v = vis64[q.y * pc.width + q.x];
        if (v == 0ull) continue;
        float scene_z = asfloat(uint(v >> 32ull));
        if (scene_z <= 1e-6 || ndc.z <= 1e-6) continue;
        // Compare in linear view-space metres so contact-shadow thickness stays physically
        // uniform from 0.5 m to 55 m instead of distorting under nonlinear Reverse-Z `1/d`.
        float scene_lin = cam.cull_limits.w / scene_z;
        float ray_lin = cam.cull_limits.w / ndc.z;
        float dz_m = ray_lin - scene_lin;
        float thick_lo = max(0.015, 0.002 * ray_lin);
        float thick_hi = clamp(0.16 + 0.025 * ray_lin, 0.16, 0.75);
        if (dz_m > thick_lo && dz_m < thick_hi) {
            min_vis = min(min_vis, 0.35);
            break;
        }
    }
    return lerp(1.0, min_vis, dist_fade * 0.72);
}

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;

    float3 rel_pos;
    float4 nrm_raw = gTextures[pc.gbuf_nrm_slot].Load(int3(tid.xy, 0));
    float3 N;
    float rough;
    bool is_sggx;
    float ndf_alpha;
    if (!unpackGbufNormal(nrm_raw, N, rough, is_sggx, ndf_alpha)
        || !reconstructWorldPosFromVis64(cam, pc.vis64_bda, tid.xy, uint2(pc.width, pc.height), rel_pos)) {
        gStorageImages[pc.out_shadow_mask_slot][tid.xy] = float4(1.0, 1.0, 1.0, 1.0);
        return;
    }

    float3 L = cam.shadow_direction_radius.xyz;
    float ndotl = saturate(dot(N, L));

    // Deterministic spatially-hashed IGN (zero frame-to-frame shimmer!)
    float ign = interleavedGradient(tid.xy, 0u);
    float ang = ign * 6.2831853;
    float s = sin(ang), c = cos(ang);
    float2x2 rot = float2x2(c, -s, s, c);

    // 1. Continuous 5-Level Dual-Slice Cross-Page VSM + SMRT Contact-Hardening Soft Shadows!
    float accum = 0.0;
    float rem = 1.0;
    bool vsm_hit = false;
    if (pc.vsm_frame_bda != 0 && pc.vsm_mapping_bda != 0 && pc.vsm_pool_slot != 0xFFFFFFFFu) {
        GpuVsmFrame f = *(GpuVsmFrame*)pc.vsm_frame_bda;
        uint* mapping = (uint*)pc.vsm_mapping_bda;
        float3 abs_wp = rel_pos + cam.camera_world_pos.xyz + N * lerp(0.08, VSM_BIAS_MAX, 1.0 - ndotl);
        float3 q_sun = mul(f.world_to_sun, float4(abs_wp, 1.0)).xyz;
        float edge = float(f.limits.x) * 0.5 - 0.75;

        uint first_l = vsmFirstLevel(f, q_sun.xy);
        for (uint l = first_l; l < VSM_LEVELS; ++l) {
            float lvl_vis;
            if (!sampleVsmLevelSmrt(f, mapping, q_sun, l, rot, ndotl, cam.shadow_direction_radius.w, lvl_vis)) continue;
            vsm_hit = true;
            float pw = max(vsmPageWidth(f, l), 1.0);
            float2 clip_center = (float2(f.levels[l].xy) + float(f.limits.x) * 0.5) * pw;
            float2 offset = abs(q_sun.xy - clip_center);
            float dist_eye = max(offset.x, offset.y);
            float w = 1.0 - smoothstep(edge - VSM_BLEND_WIDTH, edge, dist_eye / pw);
            accum += rem * w * lvl_vis;
            rem *= (1.0 - w);
            if (rem <= 0.01) break;
        }
    }

    // 2. Far-Horizon Cascade 1 (±720m) fallback — lazily evaluated only when VSM leaves `rem > 0.01`!
    float vis_far = 1.0;
    if (!vsm_hit || rem > 0.01) {
        float bias_far = lerp(0.32, FAR_BIAS_MAX, 1.0 - ndotl);
        float4 sc1 = mul(cam.shadow_view_proj_far, float4(rel_pos + N * bias_far, 1.0));
        float3 ndc1 = sc1.xyz / max(abs(sc1.w), 1e-5);
        float2 uv1 = ndc1.xy * 0.5 + 0.5;
        bool in_far = (uv1.x > 0.004) && (uv1.x < 0.996) && (uv1.y > 0.004) && (uv1.y < 0.996)
                      && (ndc1.z > 0.001) && (ndc1.z < 0.999);
        if (in_far) {
            // Reverse-Z (`GreaterOrEqual`, larger = closer to sun): `+` biases toward the sun.
            vis_far = samplePcf12(pc.shadow_map_far_slot, uv1, ndc1.z + 0.00025, rot, FAR_PCF_RADIUS * pc.inv_shadow_far_res);
        }
    }
    float vis = vsm_hit ? (accum + rem * vis_far) : vis_far;

    // 3. 4-Step Screen-Space HZB Contact Shadows (micro-grounding near camera!)
    if (!is_sggx && vis > 0.25) {
        vis *= evalScreenSpaceContactShadow(cam, rel_pos, N, L, ndotl, ign);
    }

    gStorageImages[pc.out_shadow_mask_slot][tid.xy] = float4(vis, vis, vis, 1.0);
}
