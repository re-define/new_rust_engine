// Stage 2: Per-Cluster Two-Pass Hi-Z Occlusion Culling + Official UE `SkinClusterBounds`
// + Logarithmic Depth-Bucket Histogram Counting for Front-to-Back Voxel Rasterization!
// (`cluster_occlusion.slang`, ported from UE `NaniteClusterCulling.usf` & `NaniteRasterBinning.usf`)
import common;

struct ClusterOccPush {
    uint64_t camera_bda;            // 0
    uint64_t instances_bda;         // 8
    uint64_t skin_mats_bda;         // 16
    uint64_t in_candidates_bda;     // 24
    uint64_t out_deferred_bda;      // 32
    uint64_t out_vis_tri_bda;       // 40
    uint64_t out_vis_brick_bda;     // 48 (unsorted HW brick jobs, tagged with depth_bucket << 24)
    uint64_t out_soft_brick_bda;    // 56 (unsorted SW brick jobs, tagged with depth_bucket << 24)
    uint64_t hiz_bda;               // 64
    uint64_t cluster_args_bda;      // 72 (uint[128])
    uint64_t depth_buckets_bda;     // 80 (uint[256]: 4 blocks × 64 buckets!)
    uint hiz_width;                 // 88
    uint hiz_height;                // 92
    uint hiz_footer_offset;         // 96
    uint max_vis_tri;               // 100
    uint max_vis_brick;             // 104
    uint max_soft_brick;            // 108
    uint max_deferred;              // 112
    uint pass_mode;                 // 116 (0 = Pass 1, 1 = Pass 2)
    uint _pad0;                     // 120
    uint _pad1;                     // 124 -> total 128B!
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

    // Official UE `SkinClusterBounds` (conservative union for tris, weighted blend for voxels!)
    float3 world_c;
    float world_r;
    skinClusterBounds(pc.skin_mats_bda, inst, asset, m, world_c, world_r);
    float sc = modelMaxScale(inst.model);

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

    // 3B. Unified DAG Voxel Brick Clusters -> Logarithmic Depth-Bucketed Front-to-Back Rasterization!
    // Exact UE `NaniteClusterCulling.usf:773`: `DepthToBucket(dot(ViewForward, world_c))`!
    uint vc_cnt = WaveActiveCountBits(is_brick);
    if (WaveIsFirstLane() && vc_cnt > 0u) {
        uint dummy;
        InterlockedAdd(args[63], vc_cnt, dummy); // voxel_clusters_visible
    }

    if (is_brick) {
        uint brick_count = m.vertex_count;
        GpuVoxelBrick sample_br = ((GpuVoxelBrick*)asset.bricks_bda)[m.vertex_offset];
        float brick_world_extent = sample_br.origin_size.w * 4.0 * sc;
        // View-space forward depth (`-view_z` in right-handed Vulkan view matrix!)
        float view_z = max(-mul(cam.view, float4(world_c, 1.0)).z, 0.5);
        uint depth_bucket = depthToBucket(view_z);

        float dist = max(length(world_c) - world_r, 1.0);
        float focal_px = 0.5 * float(cam.screen_and_counts.y) * abs(cam.proj[1][1]);
        float brick_px = (brick_world_extent * focal_px) / dist;

        uint* depth_buckets = (uint*)pc.depth_buckets_bda;
        uint sw_block = (pc.pass_mode == 0u) ? 0u : (2u * DEPTH_BUCKET_COUNT);
        uint hw_block = (pc.pass_mode == 0u) ? DEPTH_BUCKET_COUNT : (3u * DEPTH_BUCKET_COUNT);

        if (brick_px <= 6.5 && pc.out_soft_brick_bda != 0) {
            // Small/distant bricks (<= 6.5 px): Depth-Bucketed Compute SW Rasterizer (`brick_soft_rast`)!
            uint sw_args_base = (pc.pass_mode == 0u) ? 64u : 68u;
            uint sbase = 0u;
            InterlockedAdd(args[sw_args_base + 3u], brick_count, sbase);
            uint4* sw_out = (uint4*)pc.out_soft_brick_bda;
            uint emitted = 0u;
            for (uint bi = 0u; bi < brick_count; ++bi) {
                uint s = sbase + bi;
                if (s < pc.max_soft_brick) {
                    // Tag high 8 bits of `job.z` with logarithmic `depth_bucket` (0..63) for Front-to-Back scatter!
                    sw_out[s] = uint4(inst_idx, meshlet_idx, bi | (depth_bucket << 24u), packed_fade);
                    emitted += 1u;
                }
            }
            if (emitted > 0u) {
                uint last_s = min(sbase + emitted - 1u, pc.max_soft_brick - 1u);
                publishComputeIndirect(args + sw_args_base, last_s, 64u);
                uint dummy;
                InterlockedAdd(depth_buckets[sw_block + depth_bucket], emitted, dummy);
                InterlockedAdd(args[58], emitted, dummy); // sw_voxel_bricks_rendered
            }
        } else {
            // Larger mid-distance bricks (> 6.5 px): Depth-Bucketed HW `brick_mesh.slang` (`8` bricks/WG)!
            uint wg_count = (brick_count + 7u) / 8u;
            uint brick_args_base = (pc.pass_mode == 0u) ? 32u : 36u;
            uint hw_scat_args = (pc.pass_mode == 0u) ? 82u : 86u;
            uint bslot = 0u;
            InterlockedAdd(args[brick_args_base + 3u], wg_count, bslot);
            uint4* brick_out = (uint4*)pc.out_vis_brick_bda;
            uint emitted_wg = 0u;
            for (uint g = 0u; g < wg_count; ++g) {
                uint s = bslot + g;
                if (s < pc.max_vis_brick) {
                    brick_out[s] = uint4(inst_idx, meshlet_idx, (g * 8u) | (depth_bucket << 24u), packed_fade);
                    emitted_wg += 1u;
                }
            }
            if (emitted_wg > 0u) {
                uint last_b = min(bslot + emitted_wg - 1u, pc.max_vis_brick - 1u);
                publishMeshIndirect(args + brick_args_base, last_b);
                // Also publish compute indirect args for `brick_depth_scatter` on HW brick WGs!
                uint dummy;
                InterlockedAdd(args[hw_scat_args + 3u], emitted_wg, dummy);
                publishComputeIndirect(args + hw_scat_args, last_b, 64u);
                InterlockedAdd(depth_buckets[hw_block + depth_bucket], emitted_wg, dummy);
                InterlockedAdd(args[53], brick_count, dummy); // hw_voxel_bricks_rendered
            }
        }
    }
}
