// Stage 2: Per-Cluster Two-Pass Hi-Z Occlusion Culling + Official UE `SkinClusterBounds`
// + Conservative Clip-Space Extent Routing (HW MeshShader vs Compute SW Micro-Triangles & Voxel Bricks)
// + Logarithmic Depth-Bucket Histogram Counting for Front-to-Back Voxel Rasterization!
import common;

struct ClusterOccPush {
    uint64_t camera_bda;            // 0
    uint64_t instances_bda;         // 8
    uint64_t skin_mats_bda;         // 16
    uint64_t in_candidates_bda;     // 24
    uint64_t out_deferred_bda;      // 32
    uint64_t out_vis_tri_bda;       // 40 (HW mesh-shader triangle clusters)
    uint64_t out_soft_tri_bda;      // 48 (Compute SW micro-triangle clusters <= 28 px exact extent!)
    uint64_t out_vis_brick_bda;     // 56 (unsorted HW brick jobs, tagged with depth_bucket << 24)
    uint64_t out_soft_brick_bda;    // 64 (unsorted SW brick jobs, tagged with depth_bucket << 24)
    uint64_t hiz_bda;               // 72
    uint64_t cluster_args_bda;      // 80 (uint[144])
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
    uint in_count = min(
        (pass_mode == 0u) ? args[CARGS_CAND_PASS1 + 3u] : args[CARGS_CAND_PASS2 + 3u],
        pc.max_vis_tri
    );
    uint idx = tid.x;
    if (idx >= in_count) return;

    uint4 job = ((uint4*)pc.in_candidates_bda)[idx];
    uint inst_idx = job.x;
    uint meshlet_idx = job.y;
    uint part_slot = job.w;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    GpuMeshTableEntry eff_mesh;
    uint eff_mat_idx;
    float4x4 model;
    float4x4 lod_model;
    resolveAssemblyEffective(cam, inst, pc.skin_mats_bda, part_slot, eff_mesh, eff_mat_idx, model, lod_model);

    uint64_t page_bda;
    GpuGeomPageHeader hdr;
    GpuMeshlet m;
    fetchPagedCluster(cam, meshlet_idx, page_bda, hdr, m);

    // Official UE `SkinClusterBounds` (conservative union for tris, weighted blend for voxels!)
    float3 world_c;
    float world_r;
    skinClusterBounds(pc.skin_mats_bda, inst, model, page_bda, hdr, m, world_c, world_r);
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
        InterlockedAdd(args[CARGS_CAND_PASS2 + 3u], d_cnt, d_base);
        if (d_base < pc.max_vis_tri) {
            uint last_d = min(d_base + d_cnt - 1u, pc.max_vis_tri - 1u);
            publishComputeIndirect(args + CARGS_CAND_PASS2, last_d, 64u);
        }
        uint dummy;
        InterlockedAdd(args[CARGS_STAT_CLUSTERS_HIZ_CULLED], d_cnt, dummy);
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
            InterlockedAdd(args[CARGS_STAT_CLUSTERS_RECOVERED], r_cnt, dummy);
        }
    }

    // Conservative clip-space screen extent: guarantees SW micro-tri (`<= 28 px`) & SW brick (`<= 14 px`)
    // rasterizers NEVER receive near-plane-straddling or oversized primitives!
    float cluster_max_px = 1e10;
    float cluster_min_w = 0.0;
    bool all_in_front = vis_ok && projectSphereScreenExtent(cam, world_c, world_r, cluster_max_px, cluster_min_w);

    // 3A. Route Triangle Meshlet Clusters:
    //     - Compute SW Micro-Triangle Rasterizer (`cluster_soft_rast`, conservative screen AABB <= 28 px)
    //     - Hardware `VK_EXT_mesh_shader` (`cluster_mesh`, > 28 px, near-straddling, or alpha-cutout)
    bool has_alpha_cutout = false;
    if (is_tri && pc.materials_bda != 0) {
        GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[eff_mat_idx];
        has_alpha_cutout = (mat.pbr_params.z > 0.0);
    }
    bool is_soft_tri = is_tri && all_in_front && (pc.out_soft_tri_bda != 0)
        && !has_alpha_cutout && (cluster_max_px <= 28.0);
    bool is_hw_tri = is_tri && !is_soft_tri;

    // 3A-i. HW MeshShader Triangle Clusters (`MAX_VISIBLE_TRIS = 524,288`)
    uint max_tri_out = min(pc.max_vis_tri, 524288u);
    uint tri_args_base = (pass_mode == 0u) ? CARGS_HW_TRI_PASS1 : CARGS_HW_TRI_PASS2;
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
                InterlockedAdd(args[CARGS_STAT_TRI_CLUSTERS_P1], t_cnt, dummy);
            }
        }
    }
    if (WaveIsFirstLane() && t_tris > 0u) {
        uint dummy;
        InterlockedAdd(args[CARGS_STAT_MAIN_TRIS], t_tris, dummy);
    }
    t_base = WaveReadLaneFirst(t_base);
    if (is_hw_tri) {
        uint tslot = t_base + t_off;
        if (tslot < max_tri_out) {
            ((uint4*)pc.out_vis_tri_bda)[tslot] = job;
        }
    }

    // 3A-ii. Compute SW Micro-Triangle Clusters (`1` WG / cluster)
    uint sw_tri_base = (pass_mode == 0u) ? CARGS_SW_TRI_PASS1 : CARGS_SW_TRI_PASS2;
    uint st_cnt = WaveActiveCountBits(is_soft_tri);
    uint st_off = WavePrefixCountBits(is_soft_tri);
    uint st_base = 0u;
    if (WaveIsFirstLane() && st_cnt > 0u) {
        InterlockedAdd(args[sw_tri_base + 3u], st_cnt, st_base);
        if (st_base < max_tri_out) {
            uint last_st = min(st_base + st_cnt - 1u, max_tri_out - 1u);
            publishComputeIndirect(args + sw_tri_base, last_st, 1u);
            uint dummy;
            InterlockedAdd(args[CARGS_STAT_SW_TRI_CLUSTERS], st_cnt, dummy);
            if (pass_mode == 0u) {
                InterlockedAdd(args[CARGS_STAT_TRI_CLUSTERS_P1], st_cnt, dummy);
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
        InterlockedAdd(args[CARGS_STAT_VOXEL_CLUSTERS], vc_cnt, dummy);
    }

    if (is_brick) {
        uint brick_count = m.vertex_count;
        GpuVoxelBrick sample_br = ((GpuVoxelBrick*)(page_bda + uint64_t(hdr.bricks_off)))[m.vertex_offset];
        float brick_diag_world = sample_br.origin_size.w * (4.0 * 1.7320508) * sc;
        float focal_max = 0.5 * max(
            float(cam.screen_and_counts.x) * abs(cam.proj[0][0]),
            float(cam.screen_and_counts.y) * abs(cam.proj[1][1])
        );
        float max_brick_px = all_in_front
            ? ((brick_diag_world * focal_max) / max(cluster_min_w, 0.1))
            : 1e10;

        float view_z = max(-mul(cam.view, float4(world_c, 1.0)).z, 0.5);
        uint depth_bucket = depthToBucket(view_z);

        uint* depth_buckets = (uint*)pc.depth_buckets_bda;
        uint sw_block = (pass_mode == 0u) ? 0u : (2u * DEPTH_BUCKET_COUNT);
        uint hw_block = (pass_mode == 0u) ? DEPTH_BUCKET_COUNT : (3u * DEPTH_BUCKET_COUNT);

        // Conservative bound: `max_brick_px <= 14.0` guarantees EVERY brick fits strictly inside
        // `brick_soft_rast.slang`'s 31×31 approximate-divide window with ZERO pixel clipping!
        if (all_in_front && max_brick_px <= 14.0 && pc.out_soft_brick_bda != 0) {
            uint sw_args_base = (pass_mode == 0u) ? CARGS_SW_BRICK_PASS1 : CARGS_SW_BRICK_PASS2;
            uint sbase = 0u;
            InterlockedAdd(args[sw_args_base + 3u], brick_count, sbase);
            uint4* sw_out = (uint4*)pc.out_soft_brick_bda;
            uint emitted = 0u;
            for (uint bi = 0u; bi < brick_count; ++bi) {
                uint s = sbase + bi;
                if (s < max_soft_brick) {
                    sw_out[s] = uint4(inst_idx, meshlet_idx, bi | (depth_bucket << 24u), part_slot);
                    emitted += 1u;
                }
            }
            if (emitted > 0u) {
                uint last_s = min(sbase + emitted - 1u, max_soft_brick - 1u);
                publishComputeIndirect(args + sw_args_base, last_s, 64u);
                uint dummy;
                InterlockedAdd(depth_buckets[sw_block + depth_bucket], emitted, dummy);
                InterlockedAdd(args[CARGS_STAT_SW_BRICKS], emitted, dummy);
            }
        } else {
            uint wg_count = (brick_count + 7u) / 8u;
            uint brick_args_base = (pass_mode == 0u) ? CARGS_HW_BRICK_PASS1 : CARGS_HW_BRICK_PASS2;
            uint hw_scat_args = (pass_mode == 0u) ? CARGS_HW_BRICK_SCATTER_P1 : CARGS_HW_BRICK_SCATTER_P2;
            uint bslot = 0u;
            InterlockedAdd(args[brick_args_base + 3u], wg_count, bslot);
            uint4* brick_out = (uint4*)pc.out_vis_brick_bda;
            uint emitted_wg = 0u;
            for (uint g = 0u; g < wg_count; ++g) {
                uint s = bslot + g;
                if (s < pc.max_vis_brick) {
                    brick_out[s] = uint4(inst_idx, meshlet_idx, (g * 8u) | (depth_bucket << 24u), part_slot);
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
                InterlockedAdd(args[CARGS_STAT_HW_BRICKS], brick_count, dummy);
            }
        }
    }
}
