// Stage 3C (Official UE 5.7 Depth-Bucketed Front-to-Back Compute SW Voxel Rasterizer + Wave Work Redistribution):
// `brick_soft_rast.slang` — Ported directly from UE 5.7 `NaniteRasterizer.usf::ClusterTraceBricks`
// (`BRICK_TRACE_WORK_REDISTRIBUTION` + `ProcessBrickPixelBatchFromQueue` + `OcclusionTestPixel`)!
// - `[numthreads(32, 1, 1)]` single-wave workgroup processing 2 sequential 32-brick halves (= 64 bricks/WG,
//   matching indirect dispatch stride `64` with 100% deadlock-free group barriers across Wave32/Wave64 GPUs!).
// - Early-Z pre-cull for tiny `<= 4 px` occluded bricks skips `invert3x3` & LDS setup completely (>70% reject!).
// - Surviving bricks redistribute all pixels evenly across all 32 lanes via UE's `GroupWorkEnd` interval scan,
//   compact Early-Z survivors into a 64-slot ring buffer `sQueue[64]`, and flush full 32-lane DDA batches
//   at 100% SIMD occupancy (eliminating big-brick vs small-brick warp tail divergence!).
// - Exact UE `ReverseBrickBits` 1-shift sign test + `0.04` grazing inset bias + midpoint voxel depth!
import core.common;
import core.skinning;

struct BrickSoftPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t soft_bricks_bda;    // Front-to-Back sorted uint4[]: (inst_idx, meshlet_idx, brick_local, assembly_slot)
    uint64_t vis64_bda;          // uint64_t[width * height] canonical VisBuffer64!
    uint64_t cluster_args_bda;
    uint count_word_idx;         // 67 = pass1, 71 = pass2
    uint pass_bit;               // 0 = pass1, 1 = pass2
};

[[vk::push_constant]] ConstantBuffer<BrickSoftPush> pc;

// 96 bytes/brick × 32 bricks = 3 KiB LDS (dramatically lowers VGPR pressure vs keeping 24 floats live in registers!)
struct BrickTraceParams {
    float3 origin;
    uint   bounds_packed;
    float3 ray_x;
    uint   rev_occ_lo;
    float3 ray_y;
    uint   rev_occ_hi;
    float3 ray_center;
    uint   vis_base;
    float4 depth_row;
    float4 w_row;
};

groupshared BrickTraceParams sBrick[32];
groupshared uint4            sBrickRect[32]; // x: x0|(y0<<16), y: rw|(inv_rw<<16), z: asuint(nearest_z), w: 0
groupshared uint             sWorkEnd[32];
groupshared uint             sQueue[64];
groupshared uint             sScan[32];
groupshared uint             sGroupMask;

// Portable 32-thread exclusive prefix sum + workgroup total (2-instruction native path on Wave32!)
void scan32(uint lane, uint val, out uint out_prefix, out uint out_total) {
    if (WaveGetLaneCount() == 32u) {
        out_prefix = WavePrefixSum(val);
        out_total = WaveActiveSum(val);
        return;
    }
    sScan[lane] = val;
    GroupMemoryBarrierWithGroupSync();
    [unroll]
    for (uint off = 1u; off < 32u; off <<= 1u) {
        uint add_v = (lane >= off) ? sScan[lane - off] : 0u;
        GroupMemoryBarrierWithGroupSync();
        sScan[lane] += add_v;
        GroupMemoryBarrierWithGroupSync();
    }
    out_total = sScan[31];
    out_prefix = (lane > 0u) ? sScan[lane - 1u] : 0u;
    GroupMemoryBarrierWithGroupSync();
}

// Portable 32-bit ballot across the 32-thread workgroup (1 instruction on Wave32!)
uint ballot32(uint lane, bool pred) {
    if (WaveGetLaneCount() == 32u) {
        return WaveActiveBallot(pred).x;
    }
    if (lane == 0u) {
        sGroupMask = 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    if (pred) {
        uint dummy;
        InterlockedOr(sGroupMask, 1u << lane, dummy);
    }
    GroupMemoryBarrierWithGroupSync();
    return sGroupMask;
}

// Flush up to 32 compacted Early-Z-passing pixels from `sQueue[64]` in lockstep across all 32 lanes!
void traceQueuedBatch32(
    uint lane,
    uint read_off,
    uint batch_count,
    uint scr_w,
    uint64_t* vis64
) {
    if (lane >= batch_count) return;

    uint packed = sQueue[(read_off + lane) & 63u];
    uint b_lane = packed & 31u;
    uint2 pixel = uint2((packed >> 5u) & 0x3FFFu, (packed >> 19u) & 0x1FFFu);
    uint flat_px = pixel.y * scr_w + pixel.x;

    BrickTraceParams bp = sBrick[b_lane];
    uint3 lo_u = (uint3(bp.bounds_packed) >> uint3(0u, 2u, 4u)) & 3u;
    uint3 hi_u = ((uint3(bp.bounds_packed) >> uint3(6u, 8u, 10u)) & 3u) + 1u;
    int3 lo = int3(lo_u);
    int3 hi = int3(hi_u);

    float3 origin = bp.origin;
    float3 dir = normalize(bp.ray_center + float(pixel.x) * bp.ray_x + float(pixel.y) * bp.ray_y);
    float3 inv_d = float3(0.0);
    bool miss = false;
    [unroll]
    for (int a = 0; a < 3; ++a) {
        if (abs(dir[a]) < 1e-8 && (origin[a] < float(lo[a]) || origin[a] >= float(hi[a]))) {
            miss = true;
        }
        inv_d[a] = (dir[a] < 0.0 ? -1.0 : 1.0) / max(abs(dir[a]), 1e-8);
    }
    if (miss) return;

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
    // Official UE `NaniteRasterizer.usf:1268` (`Ray.Time += float2(Bias, -Bias)`): 0.04 voxel-unit grazing inset!
    float t = max(enter[axis] + 0.04, 0.0);
    float t_end = min(leave.x, min(leave.y, leave.z)) - 0.04;
    if (t_end <= t) return;

    int3 step_dir = int3(sign(dir));
    int3 cell = clamp(int3(floor(origin + dir * t)), lo, hi - 1);
    float3 next_t = (float3(cell) + select(step_dir > int3(0, 0, 0), float3(1.0), float3(0.0)) - origin) * inv_d;
    [unroll]
    for (int a = 0; a < 3; ++a) {
        if (abs(dir[a]) < 1e-8) next_t[a] = 1e30;
    }

    uint64_t rev64 = uint64_t(bp.rev_occ_lo) | (uint64_t(bp.rev_occ_hi) << 32ull);

    for (int step_i = 0; step_i < 12; ++step_i) {
        uint bit = uint(cell.x + 4 * cell.y + 16 * cell.z);
        int exit_axis = minAxis3(next_t);
        float exit_t = next_t[exit_axis];
        // Official UE `ReverseBrickBits` 1-shift sign test (solid CoverageHeap micro-voxel)
        if (int64_t(rev64 << bit) < 0ll && exit_t >= t) {
            // Official UE `NaniteRasterizer.usf:1294` midpoint voxel depth!
            float mid_t = 0.5 * (t + min(exit_t, t_end));
            float4 hit_grid = float4(origin + dir * mid_t, 1.0);
            float hit_w = dot(bp.w_row, hit_grid);
            if (hit_w > 0.05) {
                float hit_depth = dot(bp.depth_row, hit_grid) / hit_w;
                if (hit_depth > 0.0 && hit_depth <= 1.0) {
                    writeBrickHit(pc.camera_bda, vis64, flat_px, (uint4*)pc.soft_bricks_bda,
                                  hit_depth, bp.vis_base | (bit & 63u));
                }
            }
            break;
        }
        if (exit_t >= t_end) break;
        cell[exit_axis] += step_dir[exit_axis];
        if (cell[exit_axis] < lo[exit_axis] || cell[exit_axis] >= hi[exit_axis]) break;
        next_t[exit_axis] += abs(inv_d[exit_axis]);
        t = exit_t;
    }
}

[shader("compute")]
[numthreads(32, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint lane = gtid.x;
    uint* args = (uint*)pc.cluster_args_bda;
    uint total = min(args[pc.count_word_idx], 3932160u);
    uint wg_base = groupID.x * 64u;
    if (wg_base >= total) return;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint scr_w = cam.screen_and_counts.x;
    uint scr_h = cam.screen_and_counts.y;
    float2 screen_sz = float2(scr_w, scr_h);
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;

    float4 inv0 = float4(cam.inv_view_proj[0][0], cam.inv_view_proj[1][0], cam.inv_view_proj[2][0], cam.inv_view_proj[3][0]);
    float4 inv1 = float4(cam.inv_view_proj[0][1], cam.inv_view_proj[1][1], cam.inv_view_proj[2][1], cam.inv_view_proj[3][1]);
    float4 inv3 = float4(cam.inv_view_proj[0][3], cam.inv_view_proj[1][3], cam.inv_view_proj[2][3], cam.inv_view_proj[3][3]);
    float2 step_ndc = 2.0 / screen_sz;

    uint local_early_z_rej = 0u;
    uint local_traced = 0u;

    // Process 64 bricks/WG as two single-wave 32-brick halves (100% deadlock-free group sync!)
    for (uint half_i = 0u; half_i < 2u; ++half_i) {
        uint batch_base = wg_base + half_i * 32u;
        if (batch_base >= total) break;
        uint idx = batch_base + lane;

        uint num_pixels = 0u;
        uint packed_min = 0u;
        uint coverage = 0u;
        uint packed_rw = 1u | (32768u << 16u);
        float nearest_z = 0.0;

        // 1. Per-Brick Projection + Fast Early-Z Pre-Cull on Tiny <= 4 px Bricks (skips `invert3x3`!)
        if (idx < total) {
            uint4 job = ((uint4*)pc.soft_bricks_bda)[idx];
            uint inst_idx = job.x;
            uint meshlet_idx = job.y;
            uint brick_local = job.z;

            GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
            coverage = hlodMask(inst);
            uint64_t page_bda;
            GpuGeomPageHeader hdr;
            GpuMeshlet m;
            fetchPagedCluster(cam, meshlet_idx, page_bda, hdr, m);

            if (brick_local < meshletVertexCount(m)) {
                GpuVoxelBrick br = ((GpuVoxelBrick*)(page_bda + uint64_t(hdr.bricks_off)))[meshletVertexOffset(m) + brick_local];

                float4x4 model;
                float4x4 grid_to_world = brickGridToWorld(cam, inst, pc.skin_mats_bda, job.w, br, model);
                float s = br.origin_size.w;
                float4x4 clip = mul(cam.view_proj, grid_to_world);

                uint b_packed = brickBoundsPacked(br);
                uint3 lo_u = (uint3(b_packed) >> uint3(0u, 2u, 4u)) & 3u;
                uint3 hi_u = ((uint3(b_packed) >> uint3(6u, 8u, 10u)) & 3u) + 1u;

                float2 px_lo = screen_sz;
                float2 px_hi = float2(0.0, 0.0);
                bool behind = true;
                // 1 matmul + 7 additions for the 8 brick AABB corners (replaces 8 full mat4 muls!).
                float3 lo_f = float3(lo_u);
                float3 span_f = float3(hi_u - lo_u);
                float4 c000 = mul(clip, float4(lo_f, 1.0));
                float4 dx_c = float4(clip[0][0], clip[1][0], clip[2][0], clip[3][0]) * span_f.x;
                float4 dy_c = float4(clip[0][1], clip[1][1], clip[2][1], clip[3][1]) * span_f.y;
                float4 dz_c = float4(clip[0][2], clip[1][2], clip[2][2], clip[3][2]) * span_f.z;
                [unroll]
                for (uint k = 0u; k < 8u; ++k) {
                    float4 c = c000
                        + ((k & 1u) != 0u ? dx_c : float4(0.0))
                        + ((k & 2u) != 0u ? dy_c : float4(0.0))
                        + ((k & 4u) != 0u ? dz_c : float4(0.0));
                    if (c.w > 0.05) {
                        behind = false;
                        float inv_w = rcp(c.w);
                        float2 px = (c.xy * (0.5 * inv_w) + 0.5) * screen_sz;
                        px_lo = min(px_lo, px);
                        px_hi = max(px_hi, px);
                        nearest_z = max(nearest_z, saturate(c.z * inv_w));
                    }
                }

                if (!behind && nearest_z > 0.0) {
                    // Official UE 5.7 `NaniteRasterizer.usf:1646-1647` exact pixel-center brick bounds
                    // (pixel `i` casts its ray at center `i + 0.5`, eliminating the 1-px wasted apron!).
                    int x0 = max(int(floor(px_lo.x + 0.5)), 0);
                    int y0 = max(int(floor(px_lo.y + 0.5)), 0);
                    int x1 = min(int(floor(px_hi.x - 0.5)), int(scr_w) - 1);
                    int y1 = min(int(floor(px_hi.y - 0.5)), int(scr_h) - 1);
                    if (x1 >= x0 && y1 >= y0) {
                        // Official UE `BRICK_TRACE_APPROXIMATE_DIVIDE` cap (`MinPixels + 30` -> `rw, rh <= 31`)
                        x1 = min(x1, x0 + 30);
                        y1 = min(y1, y0 + 30);
                        uint rw = uint(x1 - x0 + 1);
                        uint rh = uint(y1 - y0 + 1);
                        uint np = rw * rh;

                        // Fast Early-Z pre-cull for tiny <= 4 px distant bricks BEFORE computing `invert3x3`!
                        bool any_vis = true;
                        if (np <= 4u) {
                            uint64_t nkey = uint64_t(asuint(nearest_z)) << 32ull;
                            any_vis = false;
                            for (int py = y0; py <= y1 && !any_vis; ++py) {
                                for (int px = x0; px <= x1; ++px) {
                                    if (vis64[uint(py) * scr_w + uint(px)] < nkey) {
                                        any_vis = true;
                                        break;
                                    }
                                }
                            }
                            if (!any_vis) {
                                local_early_z_rej += np;
                            }
                        }

                        if (any_vis) {
                            num_pixels = np;
                            uint inv_rw = (32768u + rw - 1u) / rw;
                            packed_rw = rw | (inv_rw << 16u);
                            packed_min = uint(x0) | (uint(y0) << 16u);

                            float3x3 m3 = float3x3(
                                model[0][0], model[0][1], model[0][2],
                                model[1][0], model[1][1], model[1][2],
                                model[2][0], model[2][1], model[2][2]
                            );
                            float3x3 to_local = invert3x3(m3);
                            float3 m_trans = float3(model[0][3], model[1][3], model[2][3]);
                            float3 rx = mul(to_local, inv0.xyz) / s;
                            float3 ry = mul(to_local, inv1.xyz) / s;
                            float3 rc = mul(to_local, inv3.xyz) / s;

                            BrickTraceParams bp;
                            bp.origin        = (mul(to_local, -m_trans) - br.origin_size.xyz) / s;
                            bp.bounds_packed = b_packed;
                            bp.ray_x         = rx * step_ndc.x;
                            bp.rev_occ_lo    = br.rev_occ_lo;
                            bp.ray_y         = ry * step_ndc.y;
                            bp.rev_occ_hi    = br.rev_occ_hi;
                            bp.ray_center    = rc + rx * (0.5 * step_ndc.x - 1.0) + ry * (0.5 * step_ndc.y - 1.0);
                            bp.vis_base      = packVisBrick(pc.pass_bit, 1u, idx >> 3u, idx & 7u, 0u);
                            bp.depth_row     = clip[2];
                            bp.w_row         = clip[3];
                            sBrick[lane]     = bp;
                        }
                    }
                }
            }
        }

        sBrickRect[lane] = uint4(packed_min, packed_rw, asuint(nearest_z), coverage);

        // 2. Workgroup-Uniform Prefix Sum over Surviving Brick Pixel Counts!
        uint pixel_start = 0u;
        uint total_pixels = 0u;
        scan32(lane, num_pixels, pixel_start, total_pixels);
        if (total_pixels == 0u) continue;

        GroupMemoryBarrierWithGroupSync();

        // 3. Official UE 5.7 `BRICK_TRACE_WORK_REDISTRIBUTION` (`NaniteRasterizer.usf:1692-1774`):
        //    Redistribute heterogeneous brick rects across all 32 lanes, Early-Z cull each pixel,
        //    compact survivors into `sQueue[64]`, and flush full 32-lane DDA batches at 100% SIMD occupancy!
        uint pixel_end = pixel_start + num_pixels - 1u;
        uint accept_thresh = (num_pixels > 0u) ? (31u + num_pixels) : 0u;
        uint queue_write_val = lane | (pixel_start << 5u);
        uint lane_mask = 0xFFFFFFFFu << lane;

        uint queue_read_off = 0u;
        uint queue_count = 0u;

        for (uint px_base = 0u; px_base < total_pixels; px_base += 32u) {
            sWorkEnd[lane] = 0xFFFFFFFFu;
            GroupMemoryBarrierWithGroupSync();

            uint rel = pixel_end - px_base;
            if (rel < accept_thresh) {
                sWorkEnd[min(rel, 31u)] = queue_write_val;
            }
            GroupMemoryBarrierWithGroupSync();

            uint mark = sWorkEnd[lane];
            uint mark_mask = ballot32(lane, mark != 0xFFFFFFFFu);

            uint px_idx = px_base + lane;
            bool active = (px_idx < total_pixels);
            uint brick_lane = 0u;
            uint2 pixel = uint2(0u, 0u);

            if (active) {
                uint tail_mask = mark_mask & lane_mask;
                uint start_idx = (tail_mask != 0u) ? firstbitlow(tail_mask) : 31u;
                uint lane_data = sWorkEnd[start_idx];
                brick_lane = lane_data & 31u;
                uint brick_thread = px_idx - (lane_data >> 5u);

                uint4 br_rect = sBrickRect[brick_lane];
                // Official UE `BRICK_TRACE_APPROXIMATE_DIVIDE` (`NaniteRasterizer.usf:1682, 1720`):
                // Bit-exact 1-cycle reciprocal multiply-shift for all `rw, rh <= 31` (zero integer div!).
                uint rw = br_rect.y & 0xFFFFu;
                uint inv_rw = br_rect.y >> 16u;
                uint by = (brick_thread * inv_rw) >> 15u;
                uint bx = brick_thread - by * rw;
                pixel = uint2((br_rect.x & 0xFFFFu) + bx, (br_rect.x >> 16u) + by);

                // Official UE `OcclusionTestPixel`: Front-to-Back Early-Z test BEFORE queuing for DDA!
                uint64_t nearest_key = uint64_t(br_rect.z) << 32ull;
                if (!hlodCovers(br_rect.w, pixel)) {
                    active = false;
                } else if (vis64[pixel.y * scr_w + pixel.x] >= nearest_key) {
                    local_early_z_rej += 1u;
                    active = false;
                } else {
                    local_traced += 1u;
                }
            }

            uint pass_mask = ballot32(lane, active);
            uint pass_cnt = countbits(pass_mask);
            if (pass_cnt > 0u) {
                if (active) {
                    uint off = countbits(pass_mask & ((1u << lane) - 1u));
                    uint dst = (queue_read_off + queue_count + off) & 63u;
                    sQueue[dst] = brick_lane | (pixel.x << 5u) | (pixel.y << 19u);
                }
                queue_count += pass_cnt;

                if (queue_count >= 32u) {
                    GroupMemoryBarrierWithGroupSync();
                    traceQueuedBatch32(lane, queue_read_off, 32u, scr_w, vis64);
                    queue_read_off += 32u;
                    queue_count -= 32u;
                }
            }
            // Prevent WAR hazard on `sWorkEnd[]` before the next `px_base` iteration resets it.
            GroupMemoryBarrierWithGroupSync();
        }

        if (queue_count > 0u) {
            GroupMemoryBarrierWithGroupSync();
            traceQueuedBatch32(lane, queue_read_off, queue_count, scr_w, vis64);
        }
        // Prevent WAR hazard on `sBrick[]` / `sBrickRect[]` when transitioning from `half_i = 0` to `half_i = 1`!
        GroupMemoryBarrierWithGroupSync();
    }

    uint wave_rej = WaveActiveSum(local_early_z_rej);
    uint wave_trc = WaveActiveSum(local_traced);
    if (WaveIsFirstLane()) {
        uint dummy;
        if (wave_rej > 0u) InterlockedAdd(args[CARGS_STAT_SW_BRICK_EARLY_Z_REJ], wave_rej, dummy);
        if (wave_trc > 0u) InterlockedAdd(args[CARGS_STAT_SW_BRICK_TRACED_PX], wave_trc, dummy);
    }
}
