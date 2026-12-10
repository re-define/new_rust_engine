// Stage 2: Per-Cluster Two-Pass Hi-Z Occlusion Culling + Official UE `SkinClusterBounds`
// + Hybrid HW MeshShader / Compute SW Micro-Triangle Routing (`cluster_soft_rast.slang`)
// + Logarithmic Depth-Bucket Histogram Counting for Front-to-Back Voxel Rasterization!
import common;

struct ClusterOccPush {
    uint64_t camera_bda;            // 0
    uint64_t instances_bda;         // 8
    uint64_t skin_mats_bda;         // 16
    uint64_t in_candidates_bda;     // 24
    uint64_t out_deferred_bda;      // 32
    uint64_t out_vis_tri_bda;       // 40 (HW mesh-shader triangle clusters)
    uint64_t out_soft_tri_bda;      // 48 (Compute SW micro-triangle clusters <= 24 px!)
    uint64_t out_vis_brick_bda;     // 56 (unsorted HW brick jobs, tagged with depth_bucket << 24)
    uint64_t out_soft_brick_bda;    // 64 (unsorted SW brick jobs, tagged with depth_bucket << 24)
    uint64_t hiz_bda;               // 72
    uint64_t cluster_args_bda;      // 80 (uint[128])
    uint64_t depth_buckets_bda;     // 88 (uint[256]: 4 blocks × 64 buckets!)
    uint64_t materials_bda;         // 96 (check alpha_cutoff before SW micro-tri routing!)
    uint hiz_width;                 // 104
    uint hiz_height;                // 108
    uint hiz_footer_offset;         // 112
    uint max_vis_tri;               // 116
    uint max_vis_brick;             // 120
    uint pass_and_soft_cap;         // 124 (bit 0: pass_mode, bits 1..31: max_soft_brick) -> exact 128B!
};

[[vk::push_constant]] ConstantBuffer<ClusterOccPush> pc;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint pass_mode = pc.pass_and_soft_cap & 1u;
    uint max_soft_brick = pc.pass_and_soft_cap >> 1u;
    uint* args = (uint*)pc.cluster_args_bda;
    uint in_count = min((pass_mode == 0u) ? args[19] : args[23], pc.max_vis_tri);
    uint idx = tid.x;
    if (idx >= in_count) return;

    uint4 job = ((uint4*)pc.in_candidates_bda)[idx];
    uint inst_idx = job.x;
    uint meshlet_idx = job.y;
    uint packed_fade = job.z;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    GpuMeshTableEntry mesh = instMesh(inst, cam);
    if (mesh.cluster_asset_bda == 0) return;

    GpuClusterAsset asset = *(GpuClusterAsset*)mesh.cluster_asset_bda;
    GpuMeshlet m = ((GpuMeshlet*)asset.meshlets_bda)[meshlet_idx];

    // Official UE `SkinClusterBounds` (conservative union for tris, weighted blend for voxels!)
    float3 world_c;
    float world_r;
    skinClusterBounds(pc.skin_mats_bda, cam, inst, asset, m, world_c, world_r);
    float4x4 model = instModelRel(inst, cam);
    float sc = modelMaxScale(model);

    bool frustum_ok = sphereVisibleFrustum(cam, world_c, world_r);
    bool occluded = frustum_ok && sphereOccludedByHiZ(
        cam, pc.hiz_bda, pc.hiz_width, pc.hiz_height, pc.hiz_footer_offset,
        world_c, world_r, pass_mode == 0u
    );
    bool defer_p1 = occluded && (pass_mode == 0u);
    bool vis_ok = frustum_ok && !occluded;
    bool is_brick = vis_ok && ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0u);
    bool is_tri   = vis_ok && !is_brick;

    // Coalesce Pass-1 deferred candidates across subgroup
    uint d_cnt = WaveActiveCountBits(defer_p1);
    uint d_off = WavePrefixCountBits(defer_p1);
    uint d_base = 0u;
    if (WaveIsFirstLane() && d_cnt > 0u) {
        InterlockedAdd(args[23], d_cnt, d_base);
        if (d_base < pc.max_vis_tri) {
            uint last_d = min(d_base + d_cnt - 1u, pc.max_vis_tri - 1u);
            publishComputeIndirect(args + 20u, last_d, 64u);
        }
        uint dummy;
        InterlockedAdd(args[51], d_cnt, dummy);
    }
    d_base = WaveReadLaneFirst(d_base);
    if (defer_p1) {
        uint dslot = d_base + d_off;
        if (dslot < pc.max_vis_tri) {
            ((uint4*)pc.out_deferred_bda)[dslot] = job;
        }
    }

    if (pass_mode == 1u) {
        uint r_cnt = WaveActiveCountBits(vis_ok);
        if (WaveIsFirstLane() && r_cnt > 0u) {
            uint dummy;
            InterlockedAdd(args[52], r_cnt, dummy);
        }
    }

    // 3A. Split Triangle Meshlet Clusters into:
    //     - Compute SW Micro-Triangle Rasterizer (`cluster_soft_rast`, <= 24 px, zero 2×2 quad waste!)
    //     - Hardware `VK_EXT_mesh_shader` (`cluster_mesh`, > 24 px or alpha-tested cutouts)
    float dist = max(length(world_c) - world_r, 1.0);
    float focal_px = 0.5 * float(cam.screen_and_counts.y) * abs(cam.proj[1][1]);
    float cluster_px = (world_r * 2.0 * focal_px) / dist;

    bool has_alpha_cutout = false;
    if (is_tri && pc.materials_bda != 0) {
        GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[inst.material_idx];
        has_alpha_cutout = (mat.pbr_params.z > 0.0);
    }
    bool is_soft_tri = is_tri && (pc.out_soft_tri_bda != 0) && !has_alpha_cutout
        && (cluster_px <= 24.0) && (length(world_c) > (world_r * 2.5 + 6.0));
    bool is_hw_tri = is_tri && !is_soft_tri;

    // 3A-i. HW MeshShader Triangle Clusters (`MAX_VISIBLE_TRIS = 524,288`, separate from 2M candidate queue!)
    uint max_tri_out = min(pc.max_vis_tri, 524288u);
    uint tri_args_base = (pass_mode == 0u) ? 24u : 28u;
    uint t_cnt = WaveActiveCountBits(is_hw_tri);
    uint t_off = WavePrefixCountBits(is_hw_tri);
    uint t_tris = WaveActiveSum(is_tri ? m.triangle_count : 0u);
    uint t_base = 0u;
    if (WaveIsFirstLane() && t_cnt > 0u) {
        InterlockedAdd(args[tri_args_base + 3u], t_cnt, t_base);
        if (t_base < max_tri_out) {
            uint last_t = min(t_base + t_cnt - 1u, max_tri_out - 1u);
            publishMeshIndirect(args + tri_args_base, last_t);
            uint dummy;
            if (pass_mode == 0u) {
                InterlockedAdd(args[50], t_cnt, dummy);
            }
        }
    }
    if (WaveIsFirstLane() && t_tris > 0u) {
        uint dummy;
        InterlockedAdd(args[54], t_tris, dummy);
    }
    t_base = WaveReadLaneFirst(t_base);
    if (is_hw_tri) {
        uint tslot = t_base + t_off;
        if (tslot < max_tri_out) {
            ((uint4*)pc.out_vis_tri_bda)[tslot] = job;
        }
    }

    // 3A-ii. Compute SW Micro-Triangle Clusters (`1` WG / cluster -> `args[92..95]` P1, `args[96..99]` P2)
    uint sw_tri_base = (pass_mode == 0u) ? 92u : 96u;
    uint st_cnt = WaveActiveCountBits(is_soft_tri);
    uint st_off = WavePrefixCountBits(is_soft_tri);
    uint st_base = 0u;
    if (WaveIsFirstLane() && st_cnt > 0u) {
        InterlockedAdd(args[sw_tri_base + 3u], st_cnt, st_base);
        if (st_base < max_tri_out) {
            uint last_st = min(st_base + st_cnt - 1u, max_tri_out - 1u);
            publishComputeIndirect(args + sw_tri_base, last_st, 1u); // 1 WG per micro-triangle cluster!
            uint dummy;
            InterlockedAdd(args[100], st_cnt, dummy);
            if (pass_mode == 0u) {
                InterlockedAdd(args[50], st_cnt, dummy);
            }
        }
    }
    st_base = WaveReadLaneFirst(st_base);
    if (is_soft_tri) {
        uint stslot = st_base + st_off;
        if (stslot < max_tri_out) {
            ((uint4*)pc.out_soft_tri_bda)[stslot] = job;
        }
    }

    // 3B. Unified DAG Voxel Brick Clusters -> Logarithmic Depth-Bucketed Front-to-Back Rasterization!
    uint vc_cnt = WaveActiveCountBits(is_brick);
    if (WaveIsFirstLane() && vc_cnt > 0u) {
        uint dummy;
        InterlockedAdd(args[63], vc_cnt, dummy);
    }

    if (is_brick) {
        uint brick_count = m.vertex_count;
        GpuVoxelBrick sample_br = ((GpuVoxelBrick*)asset.bricks_bda)[m.vertex_offset];
        float brick_world_extent = sample_br.origin_size.w * 4.0 * sc;
        float view_z = max(-mul(cam.view, float4(world_c, 1.0)).z, 0.5);
        uint depth_bucket = depthToBucket(view_z);
        float brick_px = (brick_world_extent * focal_px) / dist;

        uint* depth_buckets = (uint*)pc.depth_buckets_bda;
        uint sw_block = (pass_mode == 0u) ? 0u : (2u * DEPTH_BUCKET_COUNT);
        uint hw_block = (pass_mode == 0u) ? DEPTH_BUCKET_COUNT : (3u * DEPTH_BUCKET_COUNT);

        if (brick_px <= 11.5 && pc.out_soft_brick_bda != 0) {
            uint sw_args_base = (pass_mode == 0u) ? 64u : 68u;
            uint sbase = 0u;
            InterlockedAdd(args[sw_args_base + 3u], brick_count, sbase);
            uint4* sw_out = (uint4*)pc.out_soft_brick_bda;
            uint emitted = 0u;
            for (uint bi = 0u; bi < brick_count; ++bi) {
                uint s = sbase + bi;
                if (s < max_soft_brick) {
                    sw_out[s] = uint4(inst_idx, meshlet_idx, bi | (depth_bucket << 24u), packed_fade);
                    emitted += 1u;
                }
            }
            if (emitted > 0u) {
                uint last_s = min(sbase + emitted - 1u, max_soft_brick - 1u);
                publishComputeIndirect(args + sw_args_base, last_s, 64u);
                uint dummy;
                InterlockedAdd(depth_buckets[sw_block + depth_bucket], emitted, dummy);
                InterlockedAdd(args[58], emitted, dummy);
            }
        } else {
            uint wg_count = (brick_count + 7u) / 8u;
            uint brick_args_base = (pass_mode == 0u) ? 32u : 36u;
            uint hw_scat_args = (pass_mode == 0u) ? 82u : 86u;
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
                uint dummy;
                InterlockedAdd(args[hw_scat_args + 3u], emitted_wg, dummy);
                publishComputeIndirect(args + hw_scat_args, last_b, 64u);
                InterlockedAdd(depth_buckets[hw_block + depth_bucket], emitted_wg, dummy);
                InterlockedAdd(args[53], brick_count, dummy);
            }
        }
    }
}
