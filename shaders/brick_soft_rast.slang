// Stage 3C (Official UE Depth-Bucketed Front-to-Back Compute SW Voxel Rasterizer): `brick_soft_rast.slang`!
// Ported from UE `NaniteRasterizer.usf::ClusterTraceBricks`:
// - Input queue is strictly Front-to-Back depth-bucketed (`brick_depth_prefix` + `brick_depth_scatter`),
//   maximizing immediate `vis64_buf[flat_px] >= nearest_key` Early-Z rejection BEFORE running DDA!
// - Uses UE's `ReverseBrickBits` 1-shift sign test (`int64_t(rev64 << bit) < 0`) + midpoint voxel depth
//   (`0.5 * (t + exit_t)`) to eliminate entry-face Z-fighting between overlapping foliage crowns!
// - Supports all 12 hierarchical botanical foliage bones (`br.joint_idx`, ZERO WPO!).
import common;

struct BrickSoftPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t soft_bricks_bda;    // Front-to-Back sorted uint4[]: (inst_idx, meshlet_idx, brick_local, packed_fade)
    uint64_t vis64_bda;          // uint64_t[width * height] canonical VisBuffer64!
    uint64_t cluster_args_bda;   // uint[128]
    uint count_word_idx;         // 67 = pass1, 71 = pass2
    uint pass_bit;               // 0 = pass1, 1 = pass2
};

[[vk::push_constant]] ConstantBuffer<BrickSoftPush> pc;

int minAxis3(float3 v) {
    return (v.x <= v.y && v.x <= v.z) ? 0 : ((v.y <= v.z) ? 1 : 2);
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint idx = tid.x;
    uint* args = (uint*)pc.cluster_args_bda;
    uint total = args[pc.count_word_idx];
    if (idx >= total) return;

    uint4 job = ((uint4*)pc.soft_bricks_bda)[idx];
    uint inst_idx = job.x;
    uint meshlet_idx = job.y;
    uint brick_local = job.z;
    uint packed_fade = job.w;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    GpuMeshTableEntry mesh = instMesh(inst, cam);
    GpuClusterAsset asset = *(GpuClusterAsset*)mesh.cluster_asset_bda;
    GpuMeshlet m = ((GpuMeshlet*)asset.meshlets_bda)[meshlet_idx];
    if (brick_local >= m.vertex_count) return;

    GpuVoxelBrick br = ((GpuVoxelBrick*)asset.bricks_bda)[m.vertex_offset + brick_local];

    float4x4 model = instModelRel(inst, cam);
    uint skin_cnt = instSkinCount(inst);
    if (inst.skin_offset != 0xFFFFFFFFu && pc.skin_mats_bda != 0 && skin_cnt > 0u) {
        uint j = min(br.joint_idx, skin_cnt - 1u);
        float4x4 bone = ((float4x4*)pc.skin_mats_bda)[inst.skin_offset + j];
        model = mul(model, bone);
    }

    float s = br.origin_size.w;
    float4x4 grid_mat = float4x4(
        s, 0.0, 0.0, br.origin_size.x,
        0.0, s, 0.0, br.origin_size.y,
        0.0, 0.0, s, br.origin_size.z,
        0.0, 0.0, 0.0, 1.0
    );
    float4x4 grid_to_world = mul(model, grid_mat);
    float4x4 clip = mul(cam.view_proj, grid_to_world);

    uint3 lo_u = (uint3(br.bounds_packed) >> uint3(0u, 2u, 4u)) & 3u;
    uint3 hi_u = ((uint3(br.bounds_packed) >> uint3(6u, 8u, 10u)) & 3u) + 1u;
    int3 lo = int3(lo_u);
    int3 hi = int3(hi_u);

    uint scr_w = cam.screen_and_counts.x;
    uint scr_h = cam.screen_and_counts.y;
    float2 screen_sz = float2(scr_w, scr_h);

    float2 px_lo = screen_sz;
    float2 px_hi = float2(0.0, 0.0);
    float nearest_z = 0.0;
    bool behind = true;
    [unroll]
    for (uint k = 0u; k < 8u; ++k) {
        float3 gp = float3(
            (k & 1u) != 0u ? float(hi.x) : float(lo.x),
            (k & 2u) != 0u ? float(hi.y) : float(lo.y),
            (k & 4u) != 0u ? float(hi.z) : float(lo.z)
        );
        float4 c = mul(clip, float4(gp, 1.0));
        if (c.w > 0.05) {
            behind = false;
            float3 ndc = c.xyz / c.w;
            float2 px = (ndc.xy * 0.5 + 0.5) * screen_sz;
            px_lo = min(px_lo, px);
            px_hi = max(px_hi, px);
            nearest_z = max(nearest_z, saturate(ndc.z));
        }
    }
    if (behind || nearest_z <= 0.0) return;

    int x0 = clamp(int(floor(px_lo.x)), 0, int(scr_w) - 1);
    int y0 = clamp(int(floor(px_lo.y)), 0, int(scr_h) - 1);
    int x1 = clamp(int(ceil(px_hi.x)) - 1, 0, int(scr_w) - 1);
    int y1 = clamp(int(ceil(px_hi.y)) - 1, 0, int(scr_h) - 1);
    if (x1 < x0 || y1 < y0) return;
    x1 = min(x1, x0 + 11);
    y1 = min(y1, y0 + 11);

    float3x3 m3 = float3x3(
        model[0][0], model[0][1], model[0][2],
        model[1][0], model[1][1], model[1][2],
        model[2][0], model[2][1], model[2][2]
    );
    float3x3 to_local = invert3x3(m3);
    float3 m_trans = float3(model[0][3], model[1][3], model[2][3]);
    float3 origin = (mul(to_local, -m_trans) - br.origin_size.xyz) / s;

    float4 inv0 = float4(cam.inv_view_proj[0][0], cam.inv_view_proj[1][0], cam.inv_view_proj[2][0], cam.inv_view_proj[3][0]);
    float4 inv1 = float4(cam.inv_view_proj[0][1], cam.inv_view_proj[1][1], cam.inv_view_proj[2][1], cam.inv_view_proj[3][1]);
    float4 inv3 = float4(cam.inv_view_proj[0][3], cam.inv_view_proj[1][3], cam.inv_view_proj[2][3], cam.inv_view_proj[3][3]);
    float3 rx = mul(to_local, inv0.xyz) / s;
    float3 ry = mul(to_local, inv1.xyz) / s;
    float3 rc = mul(to_local, inv3.xyz) / s;
    float2 step_ndc = 2.0 / screen_sz;
    float3 ray_x = rx * step_ndc.x;
    float3 ray_y = ry * step_ndc.y;
    float3 ray_center = rc + rx * (0.5 * step_ndc.x - 1.0) + ry * (0.5 * step_ndc.y - 1.0);

    float4 depth_row = clip[2];
    float4 w_row = clip[3];
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
    GpuVoxelCell* cells = (GpuVoxelCell*)asset.cells_bda;

    // Official UE `ReverseBrickBits`: single 64-bit left-shift + sign-bit test!
    uint64_t rev64 = uint64_t(br.rev_occ_lo) | (uint64_t(br.rev_occ_hi) << 32ull);
    uint occ_lo = reversebits(br.rev_occ_hi);
    uint occ_hi = reversebits(br.rev_occ_lo);
    uint pop_lo = countbits(occ_lo);

    uint vis_base = packVisBrick(pc.pass_bit, 1u, idx >> 3u, idx & 7u, 0u);
    uint64_t nearest_key = uint64_t(asuint(nearest_z)) << 32ull;

    uint local_early_z_rej = 0u;
    uint local_traced = 0u;

    for (int py = y0; py <= y1; ++py) {
        for (int px = x0; px <= x1; ++px) {
            uint2 pixel = uint2(uint(px), uint(py));
            uint flat_px = pixel.y * scr_w + pixel.x;

            // Official UE `OcclusionTestPixel`: Front-to-Back Early-Z reject BEFORE DDA!
            if (vis64[flat_px] >= nearest_key) {
                local_early_z_rej += 1u;
                continue;
            }

            if (packed_fade != 0xFFFF0000u && !coversLodDither(pixel, packed_fade, inst_idx)) {
                continue;
            }
            local_traced += 1u;

            float3 dir = normalize(ray_center + float(pixel.x) * ray_x + float(pixel.y) * ray_y);
            float3 inv_d = float3(0.0);
            bool miss = false;
            [unroll]
            for (int a = 0; a < 3; ++a) {
                if (abs(dir[a]) < 1e-8 && (origin[a] < float(lo[a]) || origin[a] >= float(hi[a]))) {
                    miss = true;
                }
                inv_d[a] = (dir[a] < 0.0 ? -1.0 : 1.0) / max(abs(dir[a]), 1e-8);
            }
            if (miss) continue;

            float3 t0 = (float3(lo) - origin) * inv_d;
            float3 t1 = (float3(hi) - origin) * inv_d;
            float3 enter = min(t0, t1);
            float3 leave = max(t0, t1);
            [unroll]
            for (int a = 0; a < 3; ++a) {
                if (abs(dir[a]) < 1e-8) {
                    enter[a] = -1e30;
                    leave[a] = 1e30;
                }
            }
            int axis = minAxis3(-enter);
            float t = enter[axis];
            float t_end = min(leave.x, min(leave.y, leave.z));
            if (t_end <= max(t, 0.0)) continue;

            t = max(t, 0.0);
            int3 step_dir = int3(sign(dir));
            int3 cell = clamp(int3(floor(origin + dir * t + float3(step_dir) * 0.0001)), lo, hi - 1);
            float3 next_t = (float3(cell) + select(step_dir > int3(0, 0, 0), float3(1.0), float3(0.0)) - origin) * inv_d;
            [unroll]
            for (int a = 0; a < 3; ++a) {
                if (abs(dir[a]) < 1e-8) next_t[a] = 1e30;
            }

            uint px_hash = hashPixelLod(pixel, inst_idx ^ 0x4B1Du);
            for (int step_i = 0; step_i < 12; ++step_i) {
                uint bit = uint(cell.x + 4 * cell.y + 16 * cell.z);
                int exit_axis = minAxis3(next_t);
                float exit_t = next_t[exit_axis];
                // Official UE `ReverseBrickBits` 1-shift sign test!
                if (int64_t(rev64 << bit) < 0ll && exit_t >= t) {
                    uint word = (bit < 32u) ? occ_lo : occ_hi;
                    uint flag = 1u << (bit & 31u);
                    uint rank = countbits(word & (flag - 1u)) + ((bit >= 32u) ? pop_lo : 0u);
                    float op = unpackVoxelOpacity(cells[br.cell_offset + rank].exposed_mask);
                    float rnd = float(((px_hash ^ (bit * 2654435761u)) >> 16u) & 0xFFFFu) / 65535.0;
                    if (op >= 0.96 || rnd <= op) {
                        // Official UE `NaniteRasterizer.usf:1671` midpoint voxel depth!
                        float mid_t = 0.5 * (t + min(exit_t, t_end));
                        float4 hit_grid = float4(origin + dir * mid_t, 1.0);
                        float hit_w = dot(w_row, hit_grid);
                        if (hit_w > 0.05) {
                            float hit_depth = dot(depth_row, hit_grid) / hit_w;
                            if (hit_depth > 0.0 && hit_depth <= 1.0) {
                                InterlockedMax(vis64[flat_px], packVis64(hit_depth, vis_base | (bit & 63u)));
                            }
                        }
                        break;
                    }
                }
                if (exit_t >= t_end) break;
                cell[exit_axis] += step_dir[exit_axis];
                if (cell[exit_axis] < lo[exit_axis] || cell[exit_axis] >= hi[exit_axis]) break;
                next_t[exit_axis] += abs(inv_d[exit_axis]);
                t = exit_t;
            }
        }
    }

    uint wave_rej = WaveActiveSum(local_early_z_rej);
    uint wave_trc = WaveActiveSum(local_traced);
    if (WaveIsFirstLane()) {
        uint dummy;
        if (wave_rej > 0u) InterlockedAdd(args[61], wave_rej, dummy);
        if (wave_trc > 0u) InterlockedAdd(args[62], wave_trc, dummy);
    }
}
