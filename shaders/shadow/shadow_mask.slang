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
        float d = gTextures[smap_slot].SampleLevel(gSamplers[SAMPLER_NEAREST_CLAMP], uv + off, 0).r;
        vis += (receiver_z >= d) ? 1.0 : 0.0;
    }
    return vis / 12.0;
}

int2 vsmPoolTileOrigin(uint packed) {
    uint phys = (packed & 0xFFFFu) - 1u;
    uint y_off = ((packed & 0x10000u) != 0u) ? 2048u : 0u;
    return int2(
        int((phys % VSM_POOL_TILES_X) * VSM_PAGE_TEXELS),
        int((phys / VSM_POOL_TILES_X) * VSM_PAGE_TEXELS + y_off)
    );
}

float loadVsmPoolDepth(int2 tile_origin, float2 gp) {
    int2 tc = clamp(
        int2(floor(frac(gp) * float(VSM_PAGE_TEXELS))),
        int2(0, 0),
        int2(int(VSM_PAGE_TEXELS) - 1, int(VSM_PAGE_TEXELS) - 1)
    );
    return gTextures[pc.vsm_pool_slot].Load(int3(tile_origin + tc, 0)).r;
}

uint vsmFirstLevelPtr(GpuVsmFrame* f, float2 light_xy) {
    float half_pages = float(f->limits.x) * 0.5;
    float edge = half_pages - 0.75;
    [unroll]
    for (uint l = 0u; l + 1u < VSM_LEVELS; ++l) {
        int4 lv = f->levels[l];
        float pw = max(asfloat(lv.z), 1.0);
        float2 clip_center = (float2(lv.xy) + half_pages) * pw;
        float2 d = abs(light_xy - clip_center);
        if (max(d.x, d.y) < edge * pw) return l;
    }
    return VSM_LEVELS - 1u;
}

/// Wave-synchronized UE5 SMRT (Shadow Map Ray Tracing) on Dual-Slice Cross-Page VSM:
/// - Single-page wave-uniform fast path collapses all 6 Step-1 taps + dead `center_occ` into
///   ONE `GatherRed` with lossless umbra early-out (`min4 > ray_z`) and all-lit skip (`max4 <= ray_z`),
///   followed by step-major 6x MLP batched loads for `s=2` and `s=3`.
/// - Compact non-unrolled `[loop]` cross-page fallback loads `center_occ` lazily only on rare
///   unmapped/OOB neighbor pages.
bool sampleVsmLevelSmrtWave(
    GpuVsmFrame* f,
    uint* mapping,
    float3 q_sun,
    uint l,
    float pw,
    float inv_pw,
    float2x2 rot,
    float ndotl,
    float radius,
    bool want_l,
    out float out_vis
) {
    out_vis = 1.0;
    if (pw <= 0.0) return false;

    uint n = f->limits.x;
    int n_i = int(n);
    int2 level_origin = f->levels[l].xy;
    uint level_base = l * (n * n);

    float2 center_gp = q_sun.xy * inv_pw;
    float2 page_floor = floor(center_gp);
    int2 center_lp = int2(page_floor) - level_origin;
    bool coords_ok = want_l && all(center_lp >= 0) && all(center_lp < n_i);
    if (!WaveActiveAnyTrue(coords_ok)) return false;

    uint center_vid = coords_ok ? (level_base + uint(center_lp.y) * n + uint(center_lp.x)) : 0u;
    uint ref_vid = WaveActiveMax(center_vid);
    uint center_packed = 0u;
    if (WaveActiveAllTrue(!coords_ok || center_vid == ref_vid)) {
        // Wave-uniform scalarized page-table fetch (lives in Blackwell Uniform Registers).
        center_packed = mapping[ref_vid];
    } else if (coords_ok) {
        center_packed = mapping[center_vid];
    }

    bool lane_ok = coords_ok && ((center_packed & 0xFFFFu) != 0u);
    if (!WaveActiveAnyTrue(lane_ok)) return false;

    int2 center_tile = vsmPoolTileOrigin(center_packed);
    float texel_m = pw * (1.0 / float(VSM_PAGE_TEXELS));
    float bias = lerp(0.18, 0.70, 1.0 - ndotl) * max(texel_m * 1.35, 0.14);
    float max_penumbra_m = clamp(texel_m * 4.5, 0.14, 1.85);
    float SUN_TAN_ANG = max(radius, 1e-5);
    float ray_z = q_sun.z + bias;

    float r1_m = (1.0 / 9.0) * max_penumbra_m;
    float r1_tex = r1_m * inv_pw * float(VSM_PAGE_TEXELS);
    bool can_gather_s1 = (r1_tex * 0.96027704 < 0.499) && (r1_m * 0.96027704 <= texel_m * 1.5525);

    // Require margin >= max(s=3 offset, 1 texel) so every s=1..3 tap stays in `center_tile`
    // AND `base_i = floor(center_tf - 0.5)` lies strictly in `[0, 126]^2` for `GatherRed`.
    float max_offset_gp = max_penumbra_m * inv_pw * 0.96027704 + 1e-4;
    float interior_margin_gp = max(max_offset_gp, 1.0 / float(VSM_PAGE_TEXELS) + 1e-4);
    float2 center_local = center_gp - page_floor;
    bool lane_inside_page = all(center_local >= interior_margin_gp) && all(center_local <= (1.0 - interior_margin_gp));

    if (WaveActiveAllTrue(!lane_ok || lane_inside_page) && can_gather_s1) {
        if (!lane_ok) return false;
        float2 center_tf = center_local * float(VSM_PAGE_TEXELS);
        int2 base_i = int2(floor(center_tf - 0.5));
        // VSM physical pool is exact power-of-two 2048 x 4096: UV lands dead-center on
        // {base_i, base_i+(1,0), base_i+(0,1), base_i+(1,1)} strictly inside `center_tile`.
        float2 gather_uv = (float2(center_tile + base_i) + 1.0) * float2(1.0 / 2048.0, 1.0 / 4096.0);
        float4 g = gTextures[pc.vsm_pool_slot].GatherRed(gSamplers[SAMPLER_NEAREST_CLAMP], gather_uv);
        float g_min = min(min(g.x, g.y), min(g.z, g.w));
        float g_max = max(max(g.x, g.y), max(g.z, g.w));

        // Lossless umbra early-out: all 4 texels in the s=1 2x2 quad exceed `ray_z`!
        if (g_min > ray_z) {
            out_vis = 0.0;
            return true;
        }

        float2 dirs[6];
        [unroll]
        for (int r = 0; r < 6; ++r) {
            dirs[r] = mul(rot, SMRT_DISK_6[r]);
        }

        uint alive = 0x3Fu;
        if (g_max > ray_z) {
            // Mixed penumbra at s=1: resolve all 6 rays from the 4 GatherRed registers.
            // Vulkan/HLSL GatherRed order: .w=(0,0), .z=(1,0), .x=(0,1), .y=(1,1).
            [unroll]
            for (int r = 0; r < 6; ++r) {
                int2 d = int2(floor(center_tf + dirs[r] * r1_tex)) - base_i;
                float row0 = (d.x != 0) ? g.z : g.w;
                float row1 = (d.x != 0) ? g.y : g.x;
                float occ_z = (d.y != 0) ? row1 : row0;
                if (occ_z > ray_z) alive &= ~(1u << uint(r));
            }
        }
        if (alive == 0u) {
            out_vis = 0.0;
            return true;
        }

        float inv_cone_scale = rcp(SUN_TAN_ANG * 1.35);
        float min_cone_m = texel_m * (1.15 * 1.35);

        // Step 2 (s=2): issue all surviving loads back-to-back (6x MLP).
        float r2_m = (4.0 / 9.0) * max_penumbra_m;
        float r2_tex = r2_m * inv_pw * float(VSM_PAGE_TEXELS);
        float occ2[6];
        [unroll]
        for (int r = 0; r < 6; ++r) {
            occ2[r] = -1e9;
            if ((alive & (1u << uint(r))) != 0u) {
                int2 tc = int2(floor(center_tf + dirs[r] * r2_tex));
                occ2[r] = gTextures[pc.vsm_pool_slot].Load(int3(center_tile + tc, 0)).r;
            }
        }
        [unroll]
        for (int r = 0; r < 6; ++r) {
            if ((alive & (1u << uint(r))) != 0u) {
                float req_m = SMRT_DISK_LEN_6[r] * r2_m;
                if (occ2[r] > ray_z && (req_m <= min_cone_m || (occ2[r] - q_sun.z) >= req_m * inv_cone_scale)) {
                    alive &= ~(1u << uint(r));
                }
            }
        }
        if (alive == 0u) {
            out_vis = 0.0;
            return true;
        }

        // Step 3 (s=3): issue all surviving loads back-to-back (6x MLP).
        float r3_m = max_penumbra_m;
        float r3_tex = r3_m * inv_pw * float(VSM_PAGE_TEXELS);
        float occ3[6];
        [unroll]
        for (int r = 0; r < 6; ++r) {
            occ3[r] = -1e9;
            if ((alive & (1u << uint(r))) != 0u) {
                int2 tc = int2(floor(center_tf + dirs[r] * r3_tex));
                occ3[r] = gTextures[pc.vsm_pool_slot].Load(int3(center_tile + tc, 0)).r;
            }
        }
        [unroll]
        for (int r = 0; r < 6; ++r) {
            if ((alive & (1u << uint(r))) != 0u) {
                float req_m = SMRT_DISK_LEN_6[r] * r3_m;
                if (occ3[r] > ray_z && (req_m <= min_cone_m || (occ3[r] - q_sun.z) >= req_m * inv_cone_scale)) {
                    alive &= ~(1u << uint(r));
                }
            }
        }

        out_vis = float(countbits(alive)) * (1.0 / 6.0);
        return true;
    }

    // Compact non-unrolled cross-page fallback (only ~15% boundary warps) with lazy `center_occ`.
    if (!lane_ok) return false;
    bool has_center_occ = false;
    float center_occ = 0.0;
    float lit_rays = 0.0;
    [loop]
    for (int r = 0; r < 6; ++r) {
        float2 ray_dir = mul(rot, SMRT_DISK_6[r]);
        float ray_len = SMRT_DISK_LEN_6[r];
        bool occluded = false;
        [loop]
        for (int s = 1; s <= 3; ++s) {
            float frac_s = float(s) * (1.0 / 3.0);
            float sample_r = (frac_s * frac_s) * max_penumbra_m;
            float2 sample_gp = (q_sun.xy + ray_dir * sample_r) * inv_pw;
            int2 lp = int2(floor(sample_gp)) - level_origin;
            float occ_z;
            if (all(lp == center_lp)) {
                occ_z = loadVsmPoolDepth(center_tile, sample_gp);
            } else {
                uint packed = (all(lp >= 0) && all(lp < n_i))
                    ? mapping[level_base + uint(lp.y) * n + uint(lp.x)]
                    : 0u;
                if ((packed & 0xFFFFu) != 0u) {
                    occ_z = loadVsmPoolDepth(vsmPoolTileOrigin(packed), sample_gp);
                } else {
                    if (!has_center_occ) {
                        center_occ = loadVsmPoolDepth(center_tile, center_gp);
                        has_center_occ = true;
                    }
                    occ_z = center_occ;
                }
            }
            if (occ_z > ray_z) {
                float blocker_dist = occ_z - q_sun.z;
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

/// 4-Step Screen-Space HZB Contact Shadows using clip-space linear stepping, 4x parallel 32-bit
/// upper-word `vis64` loads, and division-free infinite Reverse-Z comparison.
float evalScreenSpaceContactShadow(
    float4x4 view_proj,
    float4 clip_L,
    float near_z,
    float3 rel_pos,
    float3 N,
    float jit
) {
    float cam_dist = length(rel_pos);
    float dist_fade = 1.0 - smoothstep(32.0, 55.0, cam_dist);
    float max_len = clamp(cam_dist * 0.022, 0.14, 0.45);
    float3 start_p = rel_pos + N * 0.03;

    float4 clip_start = mul(view_proj, float4(start_p, 1.0));
    float t_step = 0.25 * max_len;
    float4 clip_step = clip_L * t_step;
    float4 c = clip_start + clip_L * ((0.65 + 0.30 * jit) * t_step);

    float2 fsize = float2(pc.width, pc.height);
    bool valid_s[4];
    uint addr_s[4];
    float ray_lins[4];
    [unroll]
    for (int i = 0; i < 4; ++i) {
        float w = c.w;
        bool ok = (w > 0.05) && (near_z > 1e-6 * w);
        float inv_w = ok ? rcp(w) : 0.0;
        float2 uv = c.xy * (0.5 * inv_w) + 0.5;
        ok = ok && all(uv >= 0.002) && all(uv <= 0.998);
        uint2 q = uint2(uv * fsize);
        valid_s[i] = ok;
        addr_s[i] = (q.y * pc.width + q.x) * 2u + 1u;
        ray_lins[i] = w;
        c += clip_step;
    }

    // Issue all 4 predicated 32-bit upper-word depth loads back-to-back (4x MLP, halves load width).
    uint* vis32 = (uint*)pc.vis64_bda;
    float scene_zs[4];
    [unroll]
    for (int i = 0; i < 4; ++i) {
        scene_zs[i] = valid_s[i] ? asfloat(vis32[addr_s[i]]) : 0.0;
    }

    // Exact infinite Reverse-Z identity: clip.z == near_z => ray_lin == clip.w.
    // For scene_z > 1e-6 > 0: ray_lin - near_z / scene_z in (thick_lo, thick_hi)
    // <=> scene_z * (ray_lin - thick_lo) > near_z && scene_z * (ray_lin - thick_hi) < near_z.
    bool any_hit = false;
    [unroll]
    for (int i = 0; i < 4; ++i) {
        float sz = scene_zs[i];
        if (sz > 1e-6) {
            float rl = ray_lins[i];
            float thick_lo = max(0.015, 0.002 * rl);
            float thick_hi = clamp(0.16 + 0.025 * rl, 0.16, 0.75);
            if (sz * (rl - thick_lo) > near_z && sz * (rl - thick_hi) < near_z) {
                any_hit = true;
            }
        }
    }
    return any_hit ? lerp(1.0, 0.35, dist_fade * 0.72) : 1.0;
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 gid : SV_GroupID, uint gtid : SV_GroupIndex) {
    uint2 px = gid.xy * 8u + decodeMorton2D(gtid);
    if (px.x >= pc.width || px.y >= pc.height) return;

    GpuCamera* cam_ptr = (GpuCamera*)pc.camera_bda;
    float4 nrm_raw = gTextures[pc.gbuf_nrm_slot].Load(int3(px, 0));
    float3 N;
    float rough;
    bool is_sggx;
    float ndf_alpha;
    uint64_t v64 = ((uint64_t*)pc.vis64_bda)[px.y * pc.width + px.x];
    if (!unpackGbufNormal(nrm_raw, N, rough, is_sggx, ndf_alpha) || v64 == 0ull) {
        gStorageImages[pc.out_shadow_mask_slot][px] = float4(1.0, 1.0, 1.0, 1.0);
        return;
    }

    float rev_z = asfloat(uint(v64 >> 32ull));
    float2 ndc = (float2(px) + 0.5) / float2(pc.width, pc.height) * 2.0 - 1.0;
    float4 wp4 = mul(cam_ptr->inv_view_proj, float4(ndc, rev_z, 1.0));
    float3 rel_pos = wp4.xyz / max(abs(wp4.w), 1e-6);

    float4 sun_rad = cam_ptr->shadow_direction_radius;
    float3 L = sun_rad.xyz;
    float radius = sun_rad.w;
    float ndotl = saturate(dot(N, L));

    // Deterministic spatially-hashed IGN (zero frame-to-frame shimmer!)
    float ign = interleavedGradient(px, 0u);
    float ang = ign * 6.2831853;
    float s = sin(ang), c = cos(ang);
    float2x2 rot = float2x2(c, -s, s, c);

    // 1. Wave-synchronized 5-Level Dual-Slice Cross-Page VSM + SMRT Contact-Hardening Soft Shadows!
    float accum = 0.0;
    float rem = 1.0;
    bool vsm_hit = false;
    if (pc.vsm_frame_bda != 0 && pc.vsm_mapping_bda != 0 && pc.vsm_pool_slot != 0xFFFFFFFFu) {
        GpuVsmFrame* f = (GpuVsmFrame*)pc.vsm_frame_bda;
        uint* mapping = (uint*)pc.vsm_mapping_bda;
        float3 abs_wp = rel_pos + cam_ptr->camera_world_pos.xyz + N * lerp(0.08, VSM_BIAS_MAX, 1.0 - ndotl);
        float3 q_sun = mul(f->world_to_sun, float4(abs_wp, 1.0)).xyz;
        float half_pages = float(f->limits.x) * 0.5;
        float edge = half_pages - 0.75;

        uint first_l = vsmFirstLevelPtr(f, q_sun.xy);
        uint start_l = WaveActiveMin(first_l);
        for (uint l = start_l; l < VSM_LEVELS; ++l) {
            if (!WaveActiveAnyTrue(rem > 0.01)) break;
            float pw = max(asfloat(f->levels[l].z), 1.0);
            float inv_pw = rcp(pw);
            float2 clip_center = (float2(f->levels[l].xy) + half_pages) * pw;
            float2 offset = abs(q_sun.xy - clip_center);
            float dist_eye = max(offset.x, offset.y);
            float w = 1.0 - smoothstep(edge - VSM_BLEND_WIDTH, edge, dist_eye * inv_pw);
            // Hoist zero-weight Level-4 skip BEFORE evaluating 19-tap SMRT!
            bool want_l = (l >= first_l) && (rem > 0.01) && (w > 0.0);
            if (!WaveActiveAnyTrue(want_l)) continue;

            float lvl_vis = 1.0;
            bool hit_l = sampleVsmLevelSmrtWave(
                f, mapping, q_sun, l, pw, inv_pw, rot, ndotl, radius, want_l, lvl_vis
            );
            if (want_l && hit_l) {
                vsm_hit = true;
                accum += rem * w * lvl_vis;
                rem *= (1.0 - w);
            }
        }
    }

    // 2. Far-Horizon Cascade 1 (±720m) fallback — lazily evaluated only when VSM leaves `rem > 0.01`!
    float vis_far = 1.0;
    if (!vsm_hit || rem > 0.01) {
        float bias_far = lerp(0.32, FAR_BIAS_MAX, 1.0 - ndotl);
        float4 sc1 = mul(cam_ptr->shadow_view_proj_far, float4(rel_pos + N * bias_far, 1.0));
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

    // 3. 4-Step Screen-Space HZB Contact Shadows (hoist squared distance & ndotl guard before sqrt/matmul).
    bool want_contact = !is_sggx && (vis > 0.25) && (ndotl > 0.03) && (dot(rel_pos, rel_pos) <= 3025.0);
    if (WaveActiveAnyTrue(want_contact)) {
        float4x4 vp = cam_ptr->view_proj;
        float4 clip_L = mul(vp, float4(L, 0.0));
        float near_z = cam_ptr->cull_limits.w;
        if (want_contact) {
            vis *= evalScreenSpaceContactShadow(vp, clip_L, near_z, rel_pos, N, ign);
        }
    }

    gStorageImages[pc.out_shadow_mask_slot][px] = float4(vis, vis, vis, 1.0);
}
