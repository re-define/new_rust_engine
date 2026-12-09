// Stage 2: Per-Cluster Two-Pass Hi-Z Occlusion Culling + UE 5.7 Hybrid HW/SW Brick Routing!
// (`cluster_occlusion.slang`)
// Routes visible clusters into 3 specialized VisBuffer64 rasterizers:
// 1. Triangle Meshlet -> `cluster_mesh.slang` (HW `VK_EXT_mesh_shader`)
// 2. Large `4×4×4` Voxel Bricks (`brick_px > 5.5`) -> `brick_mesh.slang` (HW `VK_EXT_mesh_shader`)
// 3. Small/Distant `4×4×4` Voxel Bricks (`brick_px <= 5.5`) -> `brick_soft_rast.slang` (Compute SW Rasterizer!)
import common;

struct ClusterOccPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t in_candidates_bda;
    uint64_t out_deferred_bda;
    uint64_t out_vis_tri_bda;
    uint64_t out_vis_brick_bda;     // HW brick_mesh jobs (`uint4[]: inst, meshlet, brick_base, fade`)
    uint64_t out_soft_brick_bda;    // Compute SW brick_soft_rast items (`uint4[]: inst, meshlet, brick_local, fade`)
    uint64_t hiz_bda;
    uint64_t cluster_args_bda;      // uint[96]
    uint hiz_width;
    uint hiz_height;
    uint hiz_footer_offset;
    uint max_vis_tri;
    uint max_vis_brick;
    uint max_soft_brick;
    uint max_deferred;
    uint pass_mode;                 // 0 = Pass 1 (Prev Hi-Z), 1 = Pass 2 (Cur Hi-Z Recover)
    uint _pad0;
    uint _pad1;
};

[[vk::push_constant]] ConstantBuffer<ClusterOccPush> pc;

bool clusterOccludedByHiZ(GpuCamera cam, float3 center_rel, float radius, bool use_prev_rebase) {
    if (pc.hiz_bda == 0 || pc.hiz_width == 0u || pc.hiz_height == 0u) return false;
    if (radius > 92.0 || length(center_rel) < (radius + 4.5)) return false;

    float* hiz = (float*)pc.hiz_bda;
    if (hiz[pc.hiz_footer_offset + 19u] < 0.5) return false;

    float4x4 vp;
    [unroll]
    for (uint col = 0u; col < 4u; ++col) {
        vp[0][col] = hiz[pc.hiz_footer_offset + col * 4u + 0u];
        vp[1][col] = hiz[pc.hiz_footer_offset + col * 4u + 1u];
        vp[2][col] = hiz[pc.hiz_footer_offset + col * 4u + 2u];
        vp[3][col] = hiz[pc.hiz_footer_offset + col * 4u + 3u];
    }

    float3 c = center_rel;
    if (use_prev_rebase) {
        float3 prev_cam = float3(
            hiz[pc.hiz_footer_offset + 16u],
            hiz[pc.hiz_footer_offset + 17u],
            hiz[pc.hiz_footer_offset + 18u]
        );
        c += (cam.camera_world_pos.xyz - prev_cam);
    }

    float2 ndc_lo = float2(1.0, 1.0);
    float2 ndc_hi = float2(-1.0, -1.0);
    float nearest_z = 0.0;

    [unroll]
    for (uint k = 0u; k < 8u; ++k) {
        float3 sgn = float3(
            (k & 1u) != 0u ? 1.0 : -1.0,
            (k & 2u) != 0u ? 1.0 : -1.0,
            (k & 4u) != 0u ? 1.0 : -1.0
        );
        float4 clip = mul(vp, float4(c + sgn * radius, 1.0));
        if (clip.w <= 0.05 || clip.z >= clip.w) return false;
        float3 ndc = clip.xyz / clip.w;
        ndc_lo = min(ndc_lo, ndc.xy);
        ndc_hi = max(ndc_hi, ndc.xy);
        nearest_z = max(nearest_z, ndc.z);
    }

    if (ndc_lo.x < -0.99 || ndc_lo.y < -0.99 || ndc_hi.x > 0.99 || ndc_hi.y > 0.99 || ndc_lo.x > ndc_hi.x || ndc_lo.y > ndc_hi.y) {
        return false;
    }

    uint2 sz = uint2(pc.hiz_width, pc.hiz_height);
    uint2 a = min(uint2(floor((ndc_lo * 0.5 + 0.5) * float2(sz))), sz - 1u);
    uint2 b = min(uint2(ceil((ndc_hi * 0.5 + 0.5) * float2(sz))), sz - 1u);

    uint offset = 0u;
    while ((b.x - a.x) > 1u || (b.y - a.y) > 1u) {
        offset += sz.x * sz.y;
        sz = max((sz + 1u) / 2u, uint2(1u, 1u));
        a /= 2u;
        b /= 2u;
        if (sz.x == 1u && sz.y == 1u) break;
    }

    float farthest = 1.0;
    for (uint y = a.y; y <= b.y; ++y) {
        for (uint x = a.x; x <= b.x; ++x) {
            farthest = min(farthest, hiz[offset + y * sz.x + x]);
        }
    }
    return (nearest_z + 0.000012) < farthest;
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint* args = (uint*)pc.cluster_args_bda;
    uint in_count = (pc.pass_mode == 0u) ? args[19] : args[23];
    uint idx = tid.x;
    if (idx >= in_count) return;

    uint4 job = ((uint4*)pc.in_candidates_bda)[idx];
    uint inst_idx = job.x;
    uint meshlet_idx = job.y;
    uint packed_fade = job.z;

    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    GpuClusterAsset asset = *(GpuClusterAsset*)inst.cluster_asset_bda;
    GpuMeshlet m = ((GpuMeshlet*)asset.meshlets_bda)[meshlet_idx];
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;

    float sc = modelMaxScale(inst.model);
    float3 world_c = mul(inst.model, float4(m.bounds_sphere.xyz, 1.0)).xyz;
    float world_r = m.bounds_sphere.w * sc + 0.25;

    bool frustum_ok = sphereVisibleFrustum(cam, world_c, world_r);
    bool occluded = frustum_ok && clusterOccludedByHiZ(cam, world_c, world_r, pc.pass_mode == 0u);
    bool defer_p1 = occluded && (pc.pass_mode == 0u);
    bool vis_ok = frustum_ok && !occluded;
    bool is_brick = vis_ok && ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0u);
    bool is_tri   = vis_ok && !is_brick;

    // Coalesce Pass-1 deferred candidates across subgroup
    uint d_cnt = WaveActiveCountBits(defer_p1);
    uint d_off = WavePrefixCountBits(defer_p1);
    uint d_base = 0u;
    if (WaveIsFirstLane() && d_cnt > 0u) {
        InterlockedAdd(args[23], d_cnt, d_base);
        if (d_base < pc.max_deferred) {
            uint last_d = min(d_base + d_cnt - 1u, pc.max_deferred - 1u);
            publishComputeIndirect(args + 20u, last_d, 64u);
        }
        uint dummy;
        InterlockedAdd(args[51], d_cnt, dummy);
    }
    d_base = WaveReadLaneFirst(d_base);
    if (defer_p1) {
        uint dslot = d_base + d_off;
        if (dslot < pc.max_deferred) {
            ((uint4*)pc.out_deferred_bda)[dslot] = job;
        }
    }

    if (pc.pass_mode == 1u) {
        uint r_cnt = WaveActiveCountBits(vis_ok);
        if (WaveIsFirstLane() && r_cnt > 0u) {
            uint dummy;
            InterlockedAdd(args[52], r_cnt, dummy);
        }
    }

    // 3A. Triangle Meshlet Clusters -> HW `cluster_mesh.slang` (`1` WG/cluster)
    uint tri_args_base = (pc.pass_mode == 0u) ? 24u : 28u;
    uint t_cnt = WaveActiveCountBits(is_tri);
    uint t_off = WavePrefixCountBits(is_tri);
    uint t_tris = WaveActiveSum(is_tri ? m.triangle_count : 0u);
    uint t_base = 0u;
    if (WaveIsFirstLane() && t_cnt > 0u) {
        InterlockedAdd(args[tri_args_base + 3u], t_cnt, t_base);
        if (t_base < pc.max_vis_tri) {
            uint last_t = min(t_base + t_cnt - 1u, pc.max_vis_tri - 1u);
            publishMeshIndirect(args + tri_args_base, last_t);
            uint dummy;
            if (pc.pass_mode == 0u) {
                InterlockedAdd(args[50], t_cnt, dummy);
            }
            InterlockedAdd(args[54], t_tris, dummy);
        }
    }
    t_base = WaveReadLaneFirst(t_base);
    if (is_tri) {
        uint tslot = t_base + t_off;
        if (tslot < pc.max_vis_tri) {
            ((uint4*)pc.out_vis_tri_bda)[tslot] = job;
        }
    }

    // 3B. UE 5.7 Hybrid Hardware vs Compute Software Routing for `4×4×4` Sparse Voxel Bricks!
    if (is_brick) {
        uint brick_count = m.vertex_count;
        GpuVoxelBrick sample_br = ((GpuVoxelBrick*)asset.bricks_bda)[m.vertex_offset];
        float brick_world_extent = sample_br.origin_size.w * 4.0 * sc;
        float dist = max(length(world_c) - world_r, 1.0);
        float focal_px = 0.5 * float(cam.screen_and_counts.y) * abs(cam.proj[1][1]);
        float brick_px = (brick_world_extent * focal_px) / dist;

        if (brick_px <= 5.5 && pc.out_soft_brick_bda != 0) {
            // Small/distant bricks (<= 5.5 px): route to Compute Software Brick Rasterizer (`brick_soft_rast.slang`)!
            uint sw_args_base = (pc.pass_mode == 0u) ? 64u : 68u;
            uint sbase = 0u;
            InterlockedAdd(args[sw_args_base + 3u], brick_count, sbase);
            uint4* sw_out = (uint4*)pc.out_soft_brick_bda;
            for (uint bi = 0u; bi < brick_count; ++bi) {
                uint s = sbase + bi;
                if (s < pc.max_soft_brick) {
                    sw_out[s] = uint4(inst_idx, meshlet_idx, bi, packed_fade);
                }
            }
            if (sbase < pc.max_soft_brick && brick_count > 0u) {
                uint last_s = min(sbase + brick_count - 1u, pc.max_soft_brick - 1u);
                publishComputeIndirect(args + sw_args_base, last_s, 64u);
            }
            uint dummy;
            InterlockedAdd(args[58], brick_count, dummy); // sw_voxel_bricks_rendered
        } else {
            // Larger mid-distance bricks (> 5.5 px): route to HW `brick_mesh.slang` (`8` bricks/WG)!
            uint wg_count = (brick_count + 7u) / 8u;
            uint brick_args_base = (pc.pass_mode == 0u) ? 32u : 36u;
            uint bslot = 0u;
            InterlockedAdd(args[brick_args_base + 3u], wg_count, bslot);
            uint4* brick_out = (uint4*)pc.out_vis_brick_bda;
            for (uint g = 0u; g < wg_count; ++g) {
                uint s = bslot + g;
                if (s < pc.max_vis_brick) {
                    brick_out[s] = uint4(inst_idx, meshlet_idx, g * 8u, packed_fade);
                }
            }
            if (bslot < pc.max_vis_brick && wg_count > 0u) {
                uint last_b = min(bslot + wg_count - 1u, pc.max_vis_brick - 1u);
                publishMeshIndirect(args + brick_args_base, last_b);
            }
            uint dummy;
            InterlockedAdd(args[53], brick_count, dummy); // hw_voxel_bricks_rendered
        }
    }
}
