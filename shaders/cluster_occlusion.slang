// Stage 2: Per-Cluster Two-Pass Hi-Z Occlusion Culling + Dual-Route Triangle Meshlets & 4×4×4 Voxel Bricks!
// (`cluster_occlusion.slang`, inspired by `render_lab/shaders/geometry/occlusion.slang`).
// - `pass_mode == 0` (Pass 1): tests every candidate cluster's tight local `bounds_sphere` against
//   Previous-Frame Hi-Z (with camera-origin rebase!).
//     - Occluded -> deferred to `deferred_buf` + `occ_pass2_args`!
//     - Visible Triangle Cluster -> `visible_tri_buf` + `mesh_draw_pass1` (`VkDrawMeshTasksIndirectCommandEXT`)!
//     - Visible Sparse `4×4×4` Voxel Brick Cluster -> expanded into `ceil(bricks / 8)` brick jobs in
//       `visible_brick_buf` + `brick_draw_pass1` (`VkDrawMeshTasksIndirectCommandEXT`)!
// - `pass_mode == 1` (Pass 2): re-tests ONLY `deferred_buf` against freshly refreshed Mid-Frame Hi-Z
//   and emits newly disoccluded Triangle Clusters & Voxel Bricks into Pass-2 indirect draw queues!
import common;

struct ClusterOccPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t in_candidates_bda;    // Pass 0: candidates | Pass 1: deferred
    uint64_t out_deferred_bda;     // Pass 0 only
    uint64_t out_vis_tri_bda;      // uint4[] = (inst_idx, meshlet_idx, packed_fade, 0)
    uint64_t out_vis_brick_bda;    // uint4[] = (inst_idx, meshlet_idx, brick_base, packed_fade)
    uint64_t hiz_bda;
    uint64_t cluster_args_bda;     // uint[64]
    uint hiz_width;
    uint hiz_height;
    uint hiz_footer_offset;
    uint max_vis_tri;
    uint max_vis_brick;
    uint max_deferred;
    uint pass_mode;                // 0 = Pass 1 (Prev Hi-Z), 1 = Pass 2 (Cur Hi-Z Recover)
    uint _pad0;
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

    // 1. Per-Cluster 5-Plane Reverse-Z Frustum Cull + 2. Per-Cluster Two-Pass Hi-Z Occlusion Cull!
    bool frustum_ok = sphereVisibleFrustum(cam, world_c, world_r);
    bool occluded = frustum_ok && clusterOccludedByHiZ(cam, world_c, world_r, pc.pass_mode == 0u);
    bool defer_p1 = occluded && (pc.pass_mode == 0u);
    bool vis_ok = frustum_ok && !occluded;
    bool is_brick = vis_ok && ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0u);
    bool is_tri   = vis_ok && !is_brick;

    // Coalesce Pass-1 deferred candidates across subgroup (32× fewer L2 atomics!)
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
        InterlockedAdd(args[51], d_cnt, dummy); // tri_clusters_hiz_culled_pass1
    }
    d_base = WaveReadLaneFirst(d_base);
    if (defer_p1) {
        uint dslot = d_base + d_off;
        if (dslot < pc.max_deferred) {
            ((uint4*)pc.out_deferred_bda)[dslot] = job;
        }
    }

    // Coalesce Pass-2 recovery telemetry across subgroup
    if (pc.pass_mode == 1u) {
        uint r_cnt = WaveActiveCountBits(vis_ok);
        if (WaveIsFirstLane() && r_cnt > 0u) {
            uint dummy;
            InterlockedAdd(args[52], r_cnt, dummy); // tri_clusters_recovered_pass2
        }
    }

    // 3A. Coalesce Triangle Meshlet Cluster emits across subgroup -> `cluster_mesh.slang` (`1` WG/cluster!)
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
                InterlockedAdd(args[50], t_cnt, dummy); // tri_clusters_pass1
            }
            InterlockedAdd(args[54], t_tris, dummy); // effective_cluster_tris_main
        }
    }
    t_base = WaveReadLaneFirst(t_base);
    if (is_tri) {
        uint tslot = t_base + t_off;
        if (tslot < pc.max_vis_tri) {
            ((uint4*)pc.out_vis_tri_bda)[tslot] = job;
        }
    }

    // 3B. Route Sparse `4×4×4` Voxel Brick Cluster -> `brick_mesh.slang` (`8` bricks/MeshShader WG!)
    if (is_brick) {
        uint brick_count = m.vertex_count;
        uint wg_count = (brick_count + 7u) / 8u;
        uint brick_args_base = (pc.pass_mode == 0u) ? 32u : 36u;
        uint bslot = 0;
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
        InterlockedAdd(args[53], brick_count, dummy); // voxel_bricks_rendered
    }
}
